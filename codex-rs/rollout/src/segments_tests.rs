use std::fs;
use std::io;
use std::io::Seek;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use pretty_assertions::assert_eq;
use tempfile::NamedTempFile;

use super::Part;
use super::SealedStart;
use super::active_rollout_path;
use super::publish_part;

fn birth(home: &Path) -> io::Result<PathBuf> {
    let id = "019ff1a2-b3c4-7d5e-8f60-112233445566";
    let branch = home.join(id);
    fs::create_dir(&branch)?;
    let anchor = branch.join(format!("rollout-2026-08-11T18-42-07-{id}.jsonl"));
    fs::write(&anchor, b"0\n")?;
    Ok(anchor)
}

fn stage(anchor: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut staged = NamedTempFile::new_in(anchor.parent().expect("branch"))?;
    staged.write_all(bytes)?;
    staged.rewind()?;
    Ok(staged)
}

#[test]
fn restart_selects_only_published_parts_and_preserves_sealed_starts() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let anchor = birth(home.path())?;
    let compressed = anchor.with_extension("jsonl.zst");
    let parts = anchor.with_file_name("parts");
    assert_eq!(active_rollout_path(&compressed)?, anchor);
    let first_cut = Part {
        number: 1,
        byte_start: 2,
        line_start: 1,
        ordinal_start: Some(21),
        window_id: Some("first".into()),
    };
    let birth = SealedStart::scan_plain(&anchor, &Part::first())?;
    let mut active = publish_part(&anchor, &birth, &first_cut, stage(&anchor, b"1\n")?)?;
    assert_eq!(active.stream_position()?, 2);
    active.write_all(b"2\n")?;
    active.sync_all()?;
    drop(active);

    fs::write(parts.join("2.jsonl"), b"unpublished\n")?;
    fs::write(parts.join("1.start.json"), b"unpublished locations")?;
    let restarted = Part::head(&compressed)?;
    assert_eq!(restarted, first_cut);
    assert_eq!(active_rollout_path(&anchor)?, parts.join("1.jsonl"));
    assert!(restarted.at(&anchor, 2).is_err());
    let second_cut = Part {
        number: 2,
        byte_start: 6,
        line_start: 3,
        ordinal_start: Some(23),
        window_id: Some("second".into()),
    };
    let sealed = SealedStart::scan_plain(&anchor, &restarted)?;
    let mut active = publish_part(&anchor, &sealed, &second_cut, stage(&anchor, b"3\n")?)?;
    active.write_all(b"4\n")?;
    drop(active);

    let head = Part::head(&anchor)?;
    assert_eq!(head, second_cut);
    assert_eq!(head.at(&anchor, 0)?, Part::first());
    assert_eq!(head.at(&anchor, 1)?, first_cut);
    let updated: serde_json::Value =
        serde_json::from_slice(&fs::read(parts.join("1.start.json"))?)?;
    assert_eq!(
        updated["messages"]["users"],
        serde_json::json!([[1, 0], [2, 2]])
    );
    assert_eq!(active_rollout_path(&compressed)?, parts.join("2.jsonl"));
    let stale = stage(&anchor, b"stale\n")?;
    assert!(publish_part(&anchor, &sealed, &second_cut, stale).is_err());
    assert_eq!(fs::read_to_string(&anchor)?, "0\n");
    assert_eq!(fs::read_to_string(parts.join("1.jsonl"))?, "1\n2\n");
    assert_eq!(fs::read_to_string(parts.join("2.jsonl"))?, "3\n4\n");
    fs::remove_file(parts.join("1.start.json"))?;
    assert!(head.at(&anchor, 1).is_err());
    Ok(())
}

#[test]
fn broken_parts_directory_fails_only_for_its_branch_anchor() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let anchor = birth(home.path())?;
    let parts = anchor.with_file_name("parts");
    fs::create_dir(&parts)?;
    assert!(Part::head(&anchor).is_err());
    fs::write(parts.join("head.json"), b"{}")?;
    assert!(Part::head(&anchor).is_err());
    let unrelated = anchor.with_file_name("other.jsonl");
    assert_eq!(active_rollout_path(&unrelated)?, unrelated);
    fs::create_dir(home.path().join("parts"))?;
    let loose = home.path().join(anchor.file_name().expect("birth name"));
    assert_eq!(active_rollout_path(&loose)?, loose);
    Ok(())
}
