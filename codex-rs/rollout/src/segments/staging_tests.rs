use std::fs;
use std::io;
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use codex_protocol::ThreadId;
use codex_protocol::models::PermissionProfile;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;

use super::Part;
use super::stage_paginated_rollout;
use super::verify_staged_rollout;

fn paths(home: &Path, owner: ThreadId, compressed: bool) -> io::Result<(PathBuf, PathBuf)> {
    let id = ThreadId::new();
    let dir = home.join(id.to_string());
    fs::create_dir(&dir)?;
    let suffix = if compressed { ".jsonl.zst" } else { ".jsonl" };
    let name = format!("rollout-2025-06-20T03-12-00-{owner}_{id}{suffix}");
    Ok((home.join(&name), dir.join(&name)))
}

fn birth(owner: ThreadId, base: u64, copied_until: Option<u64>) -> Value {
    json!({
        "timestamp":"t", "ordinal":base, "type":"session_meta",
        "payload":{
            "session_id":owner, "id":owner, "timestamp":"t", "cwd":".",
            "originator":"test", "cli_version":"test", "source":"cli", "history_mode":"paginated",
            "subagent_history_start_ordinal":copied_until,
            "history_base":(base != 0).then(|| json!({
                "thread_id":ThreadId::new(), "end_ordinal_exclusive":base, "end_byte_offset":400
            }))
        }
    })
}

fn checkpoint(cwd: &Path, owner: ThreadId, start: u64, window: &str) -> [Value; 4] {
    [
        json!({"timestamp":"t","ordinal":start,"type":"compacted",
            "payload":{"message":"summary","replacement_history":[],"window_id":window}}),
        json!({"timestamp":"t","ordinal":start+1,"type":"world_state",
            "payload":{"full":true,"state":{}}}),
        json!({"timestamp":"t","ordinal":start+2,"type":"turn_context",
            "payload":{"turn_id":"same-turn","cwd":cwd,"approval_policy":"never",
                "sandbox_policy":{"type":"danger-full-access"},"model":"test"}}),
        json!({"timestamp":"t","ordinal":start+3,"type":"event_msg",
        "payload":{"type":"thread_settings_applied","thread_id":owner,"thread_settings":{
            "model":"test","model_provider_id":"test-provider","approval_policy":"never",
            "approvals_reviewer":"user","permission_profile":PermissionProfile::read_only(),
            "cwd":cwd,"collaboration_mode":{"mode":"default","settings":{"model":"test"}}
        }}}),
    ]
}

#[test]
fn stages_two_local_cuts_with_exact_inherited_positions_and_rechecks_recovery() -> io::Result<()> {
    for compressed in [false, true] {
        let home = tempfile::tempdir()?;
        let owner = ThreadId::new();
        let (source, destination) = paths(home.path(), owner, compressed)?;
        let mut bytes = format!("{}\r\n", birth(owner, 14, None)).into_bytes();
        let first_start = bytes.len();
        for record in checkpoint(home.path(), owner, 15, "one") {
            writeln!(bytes, "{record}")?;
        }
        let user_position = bytes.len() - first_start;
        let user = json!({"timestamp":"t","ordinal":19,"type":"event_msg",
            "payload":{"type":"user_message","message":"café 🙂","kind":"plain"}});
        write!(bytes, "  {user}\r\n")?;
        let second_start = bytes.len();
        for record in checkpoint(home.path(), owner, 20, "two") {
            writeln!(bytes, "{record}")?;
        }
        bytes.extend_from_slice(b"unfinished tail");
        let physical = if compressed {
            zstd::stream::encode_all(bytes.as_slice(), 3)?
        } else {
            bytes.clone()
        };
        fs::write(&source, &physical)?;
        let file = fs::File::options().write(true).open(&source)?;
        file.set_times(
            fs::FileTimes::new()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        )?;
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(0o640))?;
        drop(file);

        stage_paginated_rollout(&source, &destination, owner)?;
        verify_staged_rollout(&source, &destination)?;
        let head = Part::head(&destination)?;
        assert_eq!(head.number, 2);
        assert_eq!(head.byte_start, second_start as u64);
        assert_eq!(head.line_start, 6);
        assert_eq!(head.ordinal_start, Some(20));
        assert_eq!(head.window_id.as_deref(), Some("two"));
        let first = head.at(&destination, 1)?;
        assert_eq!(first.byte_start, first_start as u64);
        assert_eq!(first.ordinal_start, Some(15));
        let positions: Value = serde_json::from_slice(&fs::read(
            destination.with_file_name("parts").join("1.start.json"),
        )?)?;
        assert_eq!(
            positions["messages"],
            json!({"users":[[5,user_position]],"commentary":[]})
        );
        let mut restored = Vec::new();
        crate::open_rollout_seekable_reader(&destination, || false)?.read_to_end(&mut restored)?;
        assert_eq!(restored, bytes);
        let mut active = head.path(&destination);
        if compressed {
            assert!(!active.exists());
            active = active.with_extension("jsonl.zst");
        }
        assert_eq!(
            active.metadata()?.modified()?,
            source.metadata()?.modified()?
        );
        #[cfg(unix)]
        assert_eq!(active.metadata()?.permissions().mode() & 0o777, 0o640);
        if compressed {
            let mut file = fs::File::options().append(true).open(&destination)?;
            file.write_all(&zstd::stream::encode_all(&b"extra\n"[..], 3)?)?;
        } else {
            let mut changed = fs::read(&active)?;
            *changed.last_mut().unwrap() = b'!';
            fs::write(&active, changed)?;
        }
        assert!(verify_staged_rollout(&source, &destination).is_err());
        assert_eq!(fs::read(&source)?, physical);
    }
    Ok(())
}

#[test]
fn preserves_copied_foreign_and_unproven_checkpoints_without_cutting() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let owner = ThreadId::new();
    let (source, destination) = paths(home.path(), owner, false)?;
    let mut bytes = format!("{}\n", birth(owner, 0, Some(5))).into_bytes();
    let mut patch = checkpoint(home.path(), owner, 9, "patch");
    patch[1]["payload"]["full"] = json!(false);
    let mut gap = checkpoint(home.path(), owner, 13, "ordinal-gap");
    gap[2]["ordinal"] = json!(99);
    for bundle in [
        checkpoint(home.path(), owner, 1, "inherited"),
        checkpoint(home.path(), ThreadId::new(), 5, "foreign"),
        patch,
        gap,
        checkpoint(home.path(), owner, 17, ""),
    ] {
        for row in bundle {
            writeln!(bytes, "{row}")?;
        }
    }
    for row in &checkpoint(home.path(), owner, 21, "partial")[..3] {
        writeln!(bytes, "{row}")?;
    }
    fs::write(&source, &bytes)?;
    stage_paginated_rollout(&source, &destination, owner)?;
    assert_eq!(fs::read(&destination)?, bytes);
    assert!(!destination.with_file_name("parts").exists());
    assert_eq!(fs::read(&source)?, bytes);
    Ok(())
}

#[test]
fn rejects_wrong_owner_branch_mode_or_birth_ordinal_before_staging() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let owner = ThreadId::new();
    let (source, destination) = paths(home.path(), owner, false)?;
    let valid = birth(owner, 0, None);
    fs::write(&source, valid.to_string())?;
    assert!(stage_paginated_rollout(&source, &destination, ThreadId::new()).is_err());
    let (_, wrong) = paths(home.path(), owner, false)?;
    assert!(stage_paginated_rollout(&source, &wrong, owner).is_err());
    let mut missing_mode = valid.clone();
    missing_mode["payload"]
        .as_object_mut()
        .unwrap()
        .remove("history_mode");
    let mut legacy = valid.clone();
    legacy["payload"]["history_mode"] = json!("legacy");
    let mut unknown = valid.clone();
    unknown["payload"]["history_mode"] = json!("future");
    let mut wrong_ordinal = valid;
    wrong_ordinal["ordinal"] = json!(3);
    for invalid in [
        missing_mode,
        legacy,
        unknown,
        wrong_ordinal,
        birth(ThreadId::new(), 0, None),
    ] {
        fs::write(&source, invalid.to_string())?;
        assert!(stage_paginated_rollout(&source, &destination, owner).is_err());
        assert!(!destination.exists());
    }
    Ok(())
}
