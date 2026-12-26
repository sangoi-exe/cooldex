use std::fs;
use std::os::unix::fs::symlink;

use super::acquire;
use super::check_singleton;

#[test]
fn profile_lock_excludes_other_lanes_and_rejects_redirects() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let profile = home.path().join("chromium");
    let held = acquire(&profile)?;
    assert!(acquire(&profile).is_err());
    assert!(!profile.exists());
    drop(held);
    drop(acquire(&profile)?);

    let redirected = tempfile::tempdir()?;
    symlink(
        home.path().join("chromium.lock"),
        redirected.path().join("chromium.lock"),
    )?;
    assert!(acquire(&redirected.path().join("chromium")).is_err());
    symlink(redirected.path(), &profile)?;
    assert!(acquire(&profile).is_err());
    Ok(())
}

#[test]
fn singleton_requires_absent_same_host_pid_and_is_never_removed() -> anyhow::Result<()> {
    let host = fs::read_to_string("/proc/sys/kernel/hostname")?;
    let host = host.trim_end();
    let pid = std::process::id();
    for (owner, allowed) in [
        (format!("{host}-{pid}"), false),
        (format!("{host}-2147483647"), true),
        (format!("{host}-0"), false),
        (format!("{host}-+2147483647"), false),
        ("unknown-host-1-2147483647".to_owned(), false),
        ("malformed".to_owned(), false),
    ] {
        let home = tempfile::tempdir()?;
        let profile = home.path().join("chromium");
        fs::create_dir(&profile)?;
        let singleton = profile.join("SingletonLock");
        symlink(&owner, &singleton)?;
        assert_eq!(acquire(&profile).is_ok(), allowed, "{owner}");
        if owner == format!("{host}-{pid}") {
            check_singleton(&profile, Some(pid))?;
        }
        assert_eq!(fs::read_link(singleton)?, std::path::Path::new(&owner));
    }
    Ok(())
}
