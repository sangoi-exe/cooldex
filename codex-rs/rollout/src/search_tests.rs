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
    let root = TempDir::new()?;
    let line = br#"{"timestamp":"2025-01-01T00:00:00Z","type":"event_msg","payload":{"type":"agent_message","message":"needle"}}"#;
    let compressed = zstd::stream::encode_all(&line[..], 3)?;
    let mut expected = RolloutSearchMatches::new();
    for index in 0..7 {
        let path = birth(root.path(), Uuid::from_u128(index))?;
        std::fs::write(path.with_extension("jsonl.zst"), &compressed)?;
        expected.insert(path, Some("needle".to_string()));
    }
    std::fs::write(
        birth(root.path(), Uuid::from_u128(7))?.with_extension("jsonl.zst"),
        b"not zstd",
    )?;
    let files = search_files(root.path()).await?;
    assert_eq!(
        scan_compressed_rollout_matches(&files, "needle").await,
        expected
    );
    let query = "a".repeat(500_000);

    assert!(case_insensitive_literal_regex(&query).is_err());
    assert_eq!(
        scan_compressed_rollout_matches(&files, &query).await,
        RolloutSearchMatches::new()
    );
    assert_eq!(
        first_rollout_content_match_snippet(&root.path().join("missing.jsonl"), &query)
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
    Ok(())
}

#[tokio::test]
async fn search_maps_only_published_plain_and_compressed_parts_to_birth() -> io::Result<()> {
    let home = TempDir::new()?;
    let root = home.path().join(SESSIONS_SUBDIR);
    let anchor = birth(&root, Uuid::new_v4())?;
    let line = |text: &str| {
        format!(
            "{}\n",
            serde_json::json!({
                "timestamp": "2025-01-01T00:00:00Z",
                "type": "event_msg",
                "payload": { "type": "agent_message", "message": text }
            })
        )
    };
    let initial = line("birth");
    std::fs::write(&anchor, &initial)?;
    let mut previous = Part::first();
    let mut byte_start = initial.len() as u64;
    for (number, text) in [(1, "sealed"), (2, "active")] {
        let next = Part {
            number,
            byte_start,
            line_start: number,
            ordinal_start: None,
            window_id: None,
        };
        let bytes = line(text);
        let mut staged = tempfile::NamedTempFile::new_in(anchor.parent().expect("branch"))?;
        staged.write_all(bytes.as_bytes())?;
        let sealed = crate::segments::SealedStart::scan_plain(&anchor, &previous)?;
        drop(crate::segments::publish_part(
            &anchor, &sealed, &next, staged,
        )?);
        byte_start += bytes.len() as u64;
        previous = next;
    }
    let sealed = previous.at(&anchor, 1)?.path(&anchor);
    std::fs::write(
        sealed.with_extension("jsonl.zst"),
        zstd::stream::encode_all(std::fs::File::open(&sealed)?, 3)?,
    )?;
    std::fs::remove_file(&sealed)?;
    std::fs::write(sealed.with_file_name("3.jsonl"), line("unpublished"))?;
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
