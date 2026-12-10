use std::fs::File;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use anyhow::bail;
use tokio::net::UnixStream;
use tokio::time::Instant;

use super::Controller;
use super::RuntimePaths;
use super::STARTUP_TIMEOUT;
use super::effective_uid;

/// A particular abandoned socket, pinned until the operator decides whether to release it.
#[derive(Debug)]
pub struct OrphanSocket {
    path: PathBuf,
    pinned: File,
}

enum SocketObservation {
    Missing,
    Listening,
    Bound,
    Orphan(File),
}

impl OrphanSocket {
    /// Inspect the lane without removing its socket or starting its service.
    pub async fn inspect(executable: &Path, codex_home: &Path) -> anyhow::Result<Option<Self>> {
        let paths = RuntimePaths::prepare(executable, codex_home)?;
        let _lock = paths.lock_until(Instant::now() + STARTUP_TIMEOUT).await?;
        match inspect_socket(&paths.socket).await? {
            SocketObservation::Orphan(pinned) => Ok(Some(Self {
                path: paths.socket,
                pinned,
            })),
            SocketObservation::Missing
            | SocketObservation::Listening
            | SocketObservation::Bound => Ok(None),
        }
    }

    /// Release only the observed, still-abandoned object, then use the normal service connection.
    pub async fn reconnect(
        self,
        executable: &Path,
        codex_home: &Path,
    ) -> anyhow::Result<Controller> {
        let paths = RuntimePaths::prepare(executable, codex_home)?;
        if paths.socket != self.path {
            bail!("WhatsApp socket observation belongs to a different home or lane");
        }
        let lock = paths.lock_until(Instant::now() + STARTUP_TIMEOUT).await?;
        match inspect_socket(&paths.socket).await? {
            SocketObservation::Orphan(current) => {
                if !same_object(&self.pinned.metadata()?, &current.metadata()?) {
                    bail!("WhatsApp socket was replaced after inspection");
                }
                ensure_current(&paths.socket, &current)?;
                std::fs::remove_file(&paths.socket).context("cannot release WhatsApp socket")?;
            }
            SocketObservation::Missing
            | SocketObservation::Listening
            | SocketObservation::Bound => {}
        }
        // connect_or_start takes this same lock and owns the normal Ready handshake.
        drop(lock);
        Controller::connect(executable, codex_home).await
    }
}

async fn inspect_socket(path: &Path) -> anyhow::Result<SocketObservation> {
    let pinned = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(pinned) => pinned,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(SocketObservation::Missing),
        Err(error) => {
            return Err(error).context("cannot open WhatsApp socket without following links");
        }
    };
    let metadata = pinned
        .metadata()
        .context("cannot inspect WhatsApp socket")?;
    if !is_private_socket(&metadata) {
        bail!("WhatsApp socket must be a private user-owned socket");
    }
    ensure_current(path, &pinned)?;
    // A bound name also covers non-listeners. Avoid a disposable connection to a
    // recovered service: its broker may exit when its last client disconnects.
    if socket_is_bound(path)? {
        ensure_current(path, &pinned)?;
        return Ok(SocketObservation::Bound);
    }
    let connection = tokio::time::timeout(STARTUP_TIMEOUT, UnixStream::connect(path))
        .await
        .context("timed out inspecting WhatsApp socket liveness")?;
    let observation = match connection {
        Ok(stream) => {
            drop(stream);
            SocketObservation::Listening
        }
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            ensure_current(path, &pinned)?;
            SocketObservation::Orphan(pinned)
        }
        Err(error) => return Err(error).context("cannot inspect WhatsApp socket liveness"),
    };
    Ok(observation)
}

fn ensure_current(path: &Path, pinned: &File) -> anyhow::Result<()> {
    let current = std::fs::symlink_metadata(path).context("cannot inspect WhatsApp socket path")?;
    if !is_private_socket(&current) || !same_object(&pinned.metadata()?, &current) {
        bail!("WhatsApp socket changed during inspection");
    }
    Ok(())
}

fn is_private_socket(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_socket()
        && metadata.uid() == effective_uid()
        && metadata.mode() & 0o7777 == 0o600
}

fn same_object(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn socket_is_bound(path: &Path) -> anyhow::Result<bool> {
    let path = path.as_os_str().as_bytes();
    if path.contains(&b'\n') {
        bail!("WhatsApp socket path cannot be identified in the Unix socket table");
    }
    let table = std::fs::read("/proc/self/net/unix").context("cannot read Unix socket table")?;
    unix_table_contains(&table, path)
}

fn unix_table_contains(table: &[u8], path: &[u8]) -> anyhow::Result<bool> {
    if !table.ends_with(b"\n") {
        bail!("incomplete Unix socket table");
    }
    let mut lines = table.split(|byte| *byte == b'\n');
    let header = lines.next().unwrap_or_default();
    if !header
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty())
        .eq([
            b"Num".as_slice(),
            b"RefCount",
            b"Protocol",
            b"Flags",
            b"Type",
            b"St",
            b"Inode",
            b"Path",
        ])
    {
        bail!("invalid Unix socket table header");
    }
    let mut found = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let mut rest = line;
        for index in 0..7 {
            let first = rest
                .iter()
                .position(|byte| *byte != b' ')
                .unwrap_or(rest.len());
            rest = &rest[first..];
            let end = rest
                .iter()
                .position(|byte| *byte == b' ')
                .unwrap_or(rest.len());
            let field = &rest[..end];
            let digits = if index == 0 {
                field.strip_suffix(b":").unwrap_or_default()
            } else {
                field
            };
            if digits.is_empty()
                || !digits.iter().all(|byte| {
                    if index == 6 {
                        byte.is_ascii_digit()
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                })
            {
                bail!("invalid Unix socket table entry");
            }
            rest = &rest[end..];
        }
        if rest.strip_prefix(b" ") == Some(path) {
            found = true;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::unix_table_contains;

    #[test]
    fn unix_table_requires_valid_rows_and_compares_the_entire_raw_path() {
        let table = b"Num       RefCount Protocol Flags    Type St Inode Path\n00000000: 00000002 00000000 00000000 0001 01  123 /home/user name/service.sock\n00000000: 00000002 00000000 00000000 0001 03  456\n";
        assert!(unix_table_contains(table, b"/home/user name/service.sock").unwrap());
        assert!(!unix_table_contains(table, b"/home/user").unwrap());
        assert!(!unix_table_contains(table, b"/home/user name/service.sock more").unwrap());
        let non_utf8 =
            b"Num RefCount Protocol Flags Type St Inode Path\n0: 1 0 0 1 1 2 /home/\xff/socket\n";
        assert!(unix_table_contains(non_utf8, b"/home/\xff/socket").unwrap());
        assert!(unix_table_contains(b"not a socket table\n", b"/x").is_err());
        assert!(unix_table_contains(&table[..table.len() - 1], b"/x").is_err());
        assert!(
            unix_table_contains(
                b"Num RefCount Protocol Flags Type St Inode Path\ninvalid\n",
                b"/x"
            )
            .is_err()
        );
    }
}
