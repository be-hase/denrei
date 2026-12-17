//! Filesystem locations. `DENREI_HOME` moves everything (used by tests); `DENREI_CONTROL_SOCK`
//! moves only the control socket.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    /// Data directory: database, keys, attachments, control socket.
    pub data: PathBuf,
    pub config_file: PathBuf,
    pub logs: PathBuf,
    pub socket: PathBuf,
    pub db: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let paths = match std::env::var_os("DENREI_HOME") {
            Some(home) => Self::under(PathBuf::from(home)),
            None => {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."));
                let (data, logs) = if cfg!(target_os = "macos") {
                    (
                        home.join("Library/Application Support/denrei"),
                        home.join("Library/Logs/denrei"),
                    )
                } else {
                    (
                        home.join(".local/share/denrei"),
                        home.join(".local/state/denrei"),
                    )
                };
                let config_file = std::env::var_os("DENREI_CONFIG")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config/denrei/config.toml"));
                Self {
                    socket: data.join("control.sock"),
                    db: data.join("denrei.db"),
                    data,
                    config_file,
                    logs,
                }
            }
        };
        match std::env::var_os("DENREI_CONTROL_SOCK") {
            Some(sock) => Self {
                socket: PathBuf::from(sock),
                ..paths
            },
            None => paths,
        }
    }

    /// Everything under one directory.
    pub fn under(root: PathBuf) -> Self {
        Self {
            socket: root.join("control.sock"),
            db: root.join("denrei.db"),
            config_file: root.join("config.toml"),
            logs: root.join("logs"),
            data: root,
        }
    }

    pub fn attachments(&self) -> PathBuf {
        self.data.join("attachments")
    }
}

/// The extended attribute Time Machine reads to leave an item out of backups, with the value
/// `tmutil addexclusion` writes (the string `com.apple.backupd` as a binary property list).
/// It stays with the item when it is moved or renamed.
#[cfg(target_os = "macos")]
const BACKUP_EXCLUDE_NAME: &std::ffi::CStr = c"com.apple.metadata:com_apple_backup_excludeItem";
#[cfg(target_os = "macos")]
const BACKUP_EXCLUDE_VALUE: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";

/// Leaves `dir` out of Time Machine backups, as `tmutil addexclusion` does; setting it again
/// changes nothing. The daemon's state (database, host keys) belongs to this Mac: restoring
/// it would bring back discovery keys and address generations that devices have moved past,
/// so a restored or moved Mac pairs its devices again (docs/spec/09-setup-and-operations.md).
pub fn exclude_from_backup(dir: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: the strings are NUL-terminated, and the value is read for its length only.
        let rc = unsafe {
            libc::setxattr(
                path.as_ptr(),
                BACKUP_EXCLUDE_NAME.as_ptr(),
                BACKUP_EXCLUDE_VALUE.as_ptr().cast(),
                BACKUP_EXCLUDE_VALUE.len(),
                0,
                0,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = dir;
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn a_directory_leaves_time_machine_backups() {
        let dir = tempfile::tempdir().unwrap();
        exclude_from_backup(dir.path()).unwrap();
        exclude_from_backup(dir.path()).unwrap();
        let out = std::process::Command::new("tmutil")
            .arg("isexcluded")
            .arg(dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.starts_with("[Excluded]"), "{text}");
        assert!(exclude_from_backup(&dir.path().join("missing")).is_err());
    }
}
