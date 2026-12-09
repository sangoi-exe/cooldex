//! Source-scoped compaction certificates and bounded fallback reads for history windows.

use super::super::thread_history::CompactionProof;
use super::super::thread_history::compaction_snapshot;
use super::super::thread_history::publish_compaction_proof;
use super::*;

pub(super) struct Search {
    pub(super) rollout_id: ThreadId,
    pub(super) initial_ordinal: u64,
    pub(super) subagent_start: Option<u64>,
    pub(super) start_ordinal: u64,
    pub(super) end: Option<HistoryPosition>,
    pub(super) byte_cap: Option<u64>,
    pub(super) proof: Option<CompactionProof>,
    pub(super) anchors: Vec<(u64, u64)>,
}

pub(super) struct SearchResult {
    pub(super) checkpoint: Option<ThreadHistoryCheckpoint>,
    proof: Option<CompactionProof>,
}

pub(super) async fn resolve(
    store: &LocalThreadStore,
    rollout_id: ThreadId,
    rollout_path: &Path,
    reads: &AncestorReads,
    start_ordinal: u64,
    end: Option<HistoryPosition>,
    source_byte_cap: Option<u64>,
) -> ThreadStoreResult<Option<ThreadHistoryCheckpoint>> {
    let meta = codex_rollout::read_session_meta_line(rollout_path)
        .await
        .map_err(|err| {
            reads.record_failure(rollout_path);
            ThreadStoreError::Internal {
                message: format!(
                    "failed to read rollout metadata {}: {err}",
                    rollout_path.display()
                ),
            }
        })?
        .meta;
    let byte_cap = [
        end.map(|end| end.end_byte_offset),
        source_byte_cap,
        reads.cutoff(rollout_path).map(|end| end.end_byte_offset),
    ]
    .into_iter()
    .flatten()
    .min();
    let mut snapshot = compaction_snapshot(store, rollout_id).await?;
    if snapshot.is_none() && store.state_db.is_some() {
        // A missing projection is distinct from an upgraded projection with unknown proof.
        // Populate the ordinary page projection rather than rescanning an unindexed source on
        // every resume. A lazy, not-yet-created source is excluded by the caller's zero frontier.
        let _writer_guard = store.live_writer_locks.lock(meta.id).await;
        snapshot = compaction_snapshot(store, rollout_id).await?;
        if snapshot.is_none() {
            super::materialize_to_sqlite_with_cap(store, rollout_id, rollout_path, reads, byte_cap)
                .await?;
            snapshot = compaction_snapshot(store, rollout_id).await?;
        }
    }
    let proof = snapshot.and_then(|snapshot| snapshot.proof);
    let needs_anchors = proof.is_none_or(|proof| {
        byte_cap.is_none_or(|cap| proof.latest.is_some_and(|(_, offset)| offset > cap))
            || proof.latest.is_some_and(|(ordinal, _)| {
                end.is_some_and(|end| ordinal >= end.end_ordinal_exclusive)
            })
    });
    let mut anchors = Vec::new();
    if needs_anchors && snapshot.is_some() {
        let pool = store.thread_history_db().await?;
        let limit = byte_cap
            .and_then(|cap| i64::try_from(cap).ok())
            .unwrap_or(i64::MAX);
        let rows = sqlx::query_as::<_, (i64, i64)>(
            "SELECT rollout_byte_offset, rollout_ordinal FROM thread_turns WHERE thread_id = ? AND rollout_byte_offset IS NOT NULL AND rollout_byte_offset > 0 AND rollout_byte_offset < ? AND rollout_ordinal >= 0 ORDER BY rollout_ordinal DESC",
        )
        .bind(rollout_id.to_string())
        .bind(limit)
        .fetch_all(pool)
        .await?;
        anchors.extend(rows.into_iter().filter_map(|(offset, ordinal)| {
            Some((u64::try_from(offset).ok()?, u64::try_from(ordinal).ok()?))
        }));
    }
    let rollout = ProjectionRollout {
        path: rollout_path.to_owned(),
        reads: reads.clone(),
    };
    let search = Search {
        rollout_id,
        initial_ordinal: meta
            .history_base
            .map_or(0, |base| base.end_ordinal_exclusive),
        subagent_start: meta.subagent_history_start_ordinal,
        start_ordinal,
        end,
        byte_cap,
        proof,
        anchors,
    };
    let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
    let result = tokio::task::spawn_blocking(move || {
        let cancelled = || stop.is_closed();
        let mut file = rollout
            .reads
            .open(&rollout.path, &cancelled)
            .map_err(thread_store_io_error)?;
        search_open_file(&mut file, &rollout, search, &cancelled)
    })
    .await
    .map_err(|err| ThreadStoreError::Internal {
        message: format!("failed to join paginated checkpoint scan: {err}"),
    })?;
    drop(keep_running);
    let result = result?;
    if let (Some(snapshot), Some(proof)) = (snapshot, result.proof) {
        publish_compaction_proof(store, rollout_id, snapshot, proof).await?;
    }
    Ok(result.checkpoint)
}

pub(super) fn search_open_file(
    file: &mut (impl Read + Seek),
    rollout: &ProjectionRollout,
    search: Search,
    is_cancelled: &impl Fn() -> bool,
) -> ThreadStoreResult<SearchResult> {
    let length = file.seek(SeekFrom::End(0)).map_err(thread_store_io_error)?;
    let target = search.byte_cap.unwrap_or(length);
    if target > length {
        rollout.reads.record_failure(&rollout.path);
        return Err(thread_store_io_error(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "cutoff byte offset is past the source rollout",
        )));
    }
    let proof = search.proof.filter(|proof| {
        proof.checked_through <= length && proof.next_ordinal >= search.initial_ordinal
    });
    let in_cut = |(ordinal, byte_offset): (u64, u64)| {
        byte_offset <= target
            && search
                .end
                .is_none_or(|end| ordinal < end.end_ordinal_exclusive)
    };
    let visible = |position: (u64, u64)| {
        in_cut(position)
            && position.0 >= search.start_ordinal
            && search
                .subagent_start
                .is_none_or(|start| position.0 >= start)
    };
    let to_checkpoint = |position: (u64, u64)| ThreadHistoryCheckpoint {
        rollout_id: search.rollout_id,
        byte_offset: position.1,
        ordinal: Some(position.0),
    };

    // A certificate is useful for a frozen cut only when its latest compact is inside that cut.
    // The ordinal bound can also settle the answer before an otherwise unknown suffix.
    if let Some(proof) = proof
        && proof.latest.is_none_or(in_cut)
    {
        if proof.checked_through >= target
            || search
                .end
                .is_some_and(|end| proof.next_ordinal >= end.end_ordinal_exclusive)
        {
            return Ok(SearchResult {
                checkpoint: proof
                    .latest
                    .filter(|position| visible(*position))
                    .map(to_checkpoint),
                proof: None,
            });
        }
        let mut latest = proof.latest;
        let mut answer = proof.latest.filter(|position| visible(*position));
        let progress = scan_range(
            file,
            rollout,
            &search,
            proof.checked_through,
            proof.next_ordinal,
            target,
            is_cancelled,
            |position| {
                latest = Some(position);
                if visible(position) {
                    answer = Some(position);
                }
            },
        )?;
        return Ok(SearchResult {
            checkpoint: answer.map(to_checkpoint),
            proof: Some(CompactionProof {
                latest,
                checked_through: progress.next_offset,
                next_ordinal: progress.next_ordinal,
            }),
        });
    }

    // Turn rows identify real admitted record starts. Read newest nonoverlapping ranges first,
    // then stop as soon as the last eligible compact is known.
    let mut upper = target;
    let mut newest_progress = None;
    let mut latest_source = None;
    let mut answer = None;
    let mut reached_origin = false;
    let mut tail_ordinal_known = true;
    for (offset, ordinal) in search
        .anchors
        .iter()
        .copied()
        .chain(std::iter::once((0, search.initial_ordinal)))
    {
        if offset >= upper || ordinal < search.initial_ordinal {
            continue;
        }
        let mut range_latest = None;
        let mut range_answer = None;
        let progress = scan_range(
            file,
            rollout,
            &search,
            offset,
            ordinal,
            upper,
            is_cancelled,
            |position| {
                range_latest = Some(position);
                if visible(position) {
                    range_answer = Some(position);
                }
            },
        )?;
        if newest_progress.is_none() {
            // A frozen cap may cut the anchored record itself. Before it is admitted, its
            // ordinal is only an upper bound on the expected ordinal at that byte.
            tail_ordinal_known = offset == 0 || progress.next_ordinal > ordinal;
            newest_progress = Some(progress);
        }
        latest_source = latest_source.or(range_latest);
        answer = range_answer;
        reached_origin = offset == 0;
        if answer.is_some() || reached_origin {
            break;
        }
        upper = offset;
    }
    let proof = newest_progress.and_then(|progress| {
        (tail_ordinal_known && (latest_source.is_some() || reached_origin)).then_some(
            CompactionProof {
                latest: latest_source,
                checked_through: progress.next_offset,
                next_ordinal: progress.next_ordinal,
            },
        )
    });
    Ok(SearchResult {
        checkpoint: answer.map(to_checkpoint),
        proof,
    })
}

fn scan_range(
    file: &mut (impl Read + Seek),
    rollout: &ProjectionRollout,
    search: &Search,
    start: u64,
    expected_ordinal: u64,
    end: u64,
    is_cancelled: &impl Fn() -> bool,
    mut observe: impl FnMut((u64, u64)),
) -> ThreadStoreResult<ProjectionProgress> {
    read_projection_range(
        file,
        rollout,
        ProjectionRead {
            start_offset: start,
            expected_ordinal,
            thread_id: search.rollout_id,
            subagent_history_start_ordinal: search.subagent_start,
            end_byte_offset: Some(end),
            purpose: ProjectionReadPurpose::CheckpointQuery,
        },
        end,
        is_cancelled,
        |ordinal, byte_offset, item| {
            if matches!(item, RolloutItem::Compacted(_))
                && search.subagent_start.is_none_or(|start| ordinal >= start)
            {
                observe((ordinal, byte_offset));
            }
        },
        |_batch, _next_offset| Ok(()),
    )
}
