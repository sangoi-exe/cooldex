//! Regression coverage for rollout search error handling.

use std::io::Write;

use pretty_assertions::assert_eq;
use tempfile::TempDir;
use uuid::Uuid;

use super::*;

fn birth(root: &Path, id: Uuid) -> io::Result<PathBuf> {
    let directory = root.join(format!("2025/01/03/{id}/{id}/{id}"));
    std::fs::create_dir_all(&directory)?;
    Ok(directory.join(format!("rollout-2025-01-03T12-00-00-{id}.jsonl")))
}

#[tokio::test]
async fn compressed_search_preserves_error_handling() -> io::Result<()> {
    let home = TempDir::new()?;
    let root = home.path().join(SESSIONS_SUBDIR);
    let line = br#"{"timestamp":"2025-01-01T00:00:00Z","ordinal":1,"type":"event_msg","payload":{"type":"agent_message","message":"needle"}}"#;
    let compressed = zstd::stream::encode_all(&line[..], 3)?;
    let mut expected = HashMap::new();
    for index in 0..7 {
        let path = birth(&root, Uuid::from_u128(index))?;
        std::fs::write(path.with_extension("jsonl.zst"), &compressed)?;
        expected.insert(path, Some("needle".to_string()));
    }
    std::fs::write(
        birth(&root, Uuid::from_u128(7))?.with_extension("jsonl.zst"),
        b"not zstd",
    )?;
    let files = search_files(&root).await?;
    let hits = scan_compressed_rollout_matches(&files, "needle").await;
    let mut observed = HashMap::new();
    for hit in &hits {
        observed.insert(
            hit.file.anchor.clone(),
            first_rollout_range_match_snippet(std::slice::from_ref(hit), "needle", 1, None).await?,
        );
    }
    assert_eq!(observed, expected);
    let query = "a".repeat(500_000);

    assert!(case_insensitive_literal_regex(&query).is_err());
    assert!(
        scan_compressed_rollout_matches(&files, &query)
            .await
            .is_empty()
    );
    std::fs::remove_file(&hits[0].file.path)?;
    assert_eq!(
        first_rollout_range_match_snippet(&hits[..1], "needle", 2, None)
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
    Ok(())
}

fn segmented_fixture(home: &Path) -> io::Result<PathBuf> {
    let root = home.join(SESSIONS_SUBDIR);
    let anchor = birth(&root, Uuid::new_v4())?;
    let line = |ordinal: u64, text: &str| {
        format!(
            "{}\n",
            serde_json::json!({
                "timestamp": "2025-01-01T00:00:00Z",
                "ordinal": ordinal,
                "debug": if ordinal == 1 { "needle" } else { "" },
                "type": "event_msg",
                "payload": { "type": "agent_message", "message": text }
            })
        )
    };
    // An earlier raw hit is not a conversation match.
    let initial = line(1, "birth");
    std::fs::write(&anchor, &initial)?;
    let mut previous = Part::first();
    let mut byte_start = initial.len() as u64;
    let mut line_start = 1;
    for (number, bytes) in [
        (
            1,
            line(2, "sealed copied needle") + &line(3, "sealed admitted needle"),
        ),
        (2, line(4, "active needle")),
    ] {
        let next = Part {
            number,
            byte_start,
            line_start,
            ordinal_start: None,
            window_id: None,
        };
        let mut staged = tempfile::NamedTempFile::new_in(anchor.parent().expect("branch"))?;
        staged.write_all(bytes.as_bytes())?;
        let sealed = crate::segments::SealedStart::scan_plain(&anchor, &previous)?;
        drop(crate::segments::publish_part(
            &anchor, &sealed, &next, staged,
        )?);
        byte_start += bytes.len() as u64;
        line_start += bytes.lines().count() as u64;
        previous = next;
    }
    let sealed = previous.at(&anchor, 1)?.path(&anchor);
    std::fs::write(
        sealed.with_extension("jsonl.zst"),
        zstd::stream::encode_all(std::fs::File::open(&sealed)?, 3)?,
    )?;
    std::fs::remove_file(&sealed)?;
    std::fs::write(sealed.with_file_name("3.jsonl"), line(5, "unpublished"))?;
    Ok(anchor)
}

#[tokio::test]
#[cfg(unix)]
async fn linked_collection_joins_search_hits_only_to_the_physical_birth() -> io::Result<()> {
    let home = TempDir::new()?;
    let target = home.path().join("archived_sessions/history");
    std::fs::create_dir_all(&target)?;
    std::os::unix::fs::symlink(&target, home.path().join(SESSIONS_SUBDIR))?;
    let birth = segmented_fixture(home.path())?;
    let collection = crate::RolloutCollection::resolve(home.path(), SESSIONS_SUBDIR)?;
    let physical = birth.canonicalize()?;
    let unrelated = home
        .path()
        .join(ARCHIVED_SESSIONS_SUBDIR)
        .join(birth.strip_prefix(&collection.configured).unwrap());
    for rg in [Path::new("rg"), Path::new("missing-rg-for-test")] {
        let matches = search_rollout_paths(rg, home.path(), false, "active").await?;
        assert_eq!(matches, HashSet::from([birth.clone()]));
        let key = collection.rollout_key(&birth);
        assert_eq!(
            key,
            collection.rollout_key(&physical.with_extension("jsonl.zst"))
        );
        assert_ne!(key, collection.rollout_key(&unrelated));
    }
    Ok(())
}

#[tokio::test]
async fn search_maps_only_published_plain_and_compressed_parts_to_birth() -> io::Result<()> {
    let home = TempDir::new()?;
    let anchor = segmented_fixture(home.path())?;
    for rg in [Path::new("rg"), Path::new("missing-rg-for-test")] {
        for term in ["sealed", "active", "unpublished"] {
            let matches = search_rollout_paths(rg, home.path(), false, term).await?;
            if term == "unpublished" {
                assert!(matches.is_empty());
            } else {
                assert_eq!(matches, HashSet::from([anchor.clone()]));
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn birth_hit_never_opens_the_unrelated_tail() -> io::Result<()> {
    let home = TempDir::new()?;
    let anchor = segmented_fixture(home.path())?;
    std::fs::remove_file(Part::head(&anchor)?.path(&anchor))?;
    let hits = search_rollout_matches(
        Path::new("missing-rg-for-test"),
        home.path(),
        false,
        "birth",
    )
    .await?;
    assert_eq!(
        first_rollout_range_match_snippet(&hits[&anchor], "birth", 1, None).await?,
        Some("birth".to_string())
    );
    Ok(())
}

#[tokio::test]
async fn late_hit_does_not_reopen_unmatched_sealed_history() -> io::Result<()> {
    let home = TempDir::new()?;
    let anchor = segmented_fixture(home.path())?;
    let hits = search_rollout_matches(
        Path::new("missing-rg-for-test"),
        home.path(),
        false,
        "active",
    )
    .await?;
    let head = Part::head(&anchor)?;
    std::fs::remove_file(&anchor)?;
    std::fs::remove_file(
        head.at(&anchor, 1)?
            .path(&anchor)
            .with_extension("jsonl.zst"),
    )?;
    assert_eq!(
        first_rollout_range_match_snippet(&hits[&anchor], "active", 1, None).await?,
        Some("active needle".to_string())
    );
    Ok(())
}

#[tokio::test]
async fn earlier_compressed_hit_respects_copied_context_and_frozen_bounds() -> io::Result<()> {
    let home = TempDir::new()?;
    let anchor = segmented_fixture(home.path())?;
    let matches = search_rollout_matches(
        Path::new("missing-rg-for-test"),
        home.path(),
        false,
        "needle",
    )
    .await?;
    let hits = &matches[&anchor];
    let head = Part::head(&anchor)?;
    let sealed = head
        .at(&anchor, 1)?
        .path(&anchor)
        .with_extension("jsonl.zst");
    let mut end = HistoryPosition {
        thread_id: crate::rollout_id_from_path(&anchor).expect("fixture id"),
        end_ordinal_exclusive: 4,
        end_byte_offset: head.byte_start,
    };
    assert_eq!(
        first_rollout_range_match_snippet(hits, "needle", 3, Some(end)).await?,
        Some("sealed admitted needle".to_owned())
    );
    end.end_ordinal_exclusive = 3;
    assert_eq!(
        first_rollout_range_match_snippet(hits, "needle", 3, Some(end)).await?,
        None
    );
    end.end_ordinal_exclusive = 5;
    assert_eq!(
        first_rollout_range_match_snippet(hits, "needle", 4, Some(end)).await?,
        None
    );
    assert_eq!(
        first_rollout_range_match_snippet(hits, "needle", 4, None).await?,
        Some("active needle".to_owned())
    );
    std::fs::remove_file(sealed)?;
    assert_eq!(
        first_rollout_range_match_snippet(hits, "needle", 2, Some(end)).await?,
        Some("sealed copied needle".to_owned())
    );
    Ok(())
}
