//! Filesystem locations. `DENREI_HOME` moves everything (used by tests); `DENREI_CONTROL_SOCK`
//! moves only the control socket.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    /// Data directory: database, keys, attachments, control socket.
    pub data: PathBuf,
    pub config_file: PathBuf,
    /// Whether the config file's directory is denrei's own (`~/.config/denrei`, or the data
    /// directory), not one `DENREI_CONFIG` points into.
    pub config_dir_is_own: bool,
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
                let default_config = home.join(".config/denrei/config.toml");
                let config_file = std::env::var_os("DENREI_CONFIG")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| default_config.clone());
                Self {
                    socket: data.join("control.sock"),
                    db: data.join("denrei.db"),
                    data,
                    config_dir_is_own: config_file == default_config,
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
            config_dir_is_own: true,
            logs: root.join("logs"),
            data: root,
        }
    }

    pub fn attachments(&self) -> PathBuf {
        self.data.join("attachments")
    }

    /// The database and its SQLite companions.
    pub fn db_files(&self) -> [PathBuf; 3] {
        let with = |suffix: &str| {
            let mut p = self.db.clone().into_os_string();
            p.push(suffix);
            PathBuf::from(p)
        };
        [self.db.clone(), with("-wal"), with("-shm")]
    }

    /// denrei's own directories and files that only the user may read, each with the mode it
    /// should have. The config file's directory is in it only when it is denrei's own;
    /// `key_files` adds the host key files.
    fn private_items(&self, key_files: bool) -> Vec<(&'static str, PathBuf, u32)> {
        let mut items = vec![("data directory", self.data.clone(), 0o700)];
        if self.config_dir_is_own
            && let Some(dir) = self.config_file.parent()
            && dir != self.data
        {
            items.push(("config directory", dir.to_path_buf(), 0o700));
        }
        items.push(("config file", self.config_file.clone(), 0o600));
        items.push(("log directory", self.logs.clone(), 0o700));
        for (name, p) in ["database", "database WAL", "database shared memory"]
            .into_iter()
            .zip(self.db_files())
        {
            items.push((name, p, 0o600));
        }
        if key_files {
            items.push(("host signing key", self.data.join("host_sign.pem"), 0o600));
            items.push(("host box key", self.data.join("host_box.pem"), 0o600));
        }
        items
    }

    /// Takes group and other access away from denrei's own directories and files (the host
    /// key files included) made with looser modes by earlier versions. Each is opened without
    /// following a link and changed through that descriptor, and only when it is this user's,
    /// of the kind expected (a directory, or a regular file with no other names). Links,
    /// anything else and anything missing are left alone, as is the config file when its
    /// directory is a link.
    pub fn fix_modes(&self) {
        let config_dir_linked = self.config_file.parent().is_some_and(|d| {
            std::fs::symlink_metadata(d).is_ok_and(|m| m.file_type().is_symlink())
        });
        for (name, path, mode) in self.private_items(true) {
            if config_dir_linked && path == self.config_file {
                continue;
            }
            match make_private(&path, mode == 0o700) {
                Ok(Some(wanted)) => tracing::info!(
                    path = %path.display(), mode = %format!("{wanted:o}"), "made the {name} private"
                ),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "cannot make the {name} private")
                }
            }
        }
    }

    /// The modes of denrei's own directories and files, for `denrei doctor`: each item that
    /// exists, and whether only the user can use it. `key_files` adds the host key files.
    pub fn mode_report(&self, key_files: bool) -> Vec<(String, Result<String, String>)> {
        let items = self.private_items(key_files);
        let me = unsafe { libc::getuid() };
        items
            .into_iter()
            .filter_map(|(name, path, _)| {
                let meta = match std::fs::symlink_metadata(&path) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                    Err(e) => {
                        return Some((
                            name.to_owned(),
                            Err(format!("{}: can't be checked: {e}", path.display())),
                        ));
                    }
                };
                let mode = meta.permissions().mode() & 0o777;
                let shown = format!("{} ({mode:o})", path.display());
                let result = if std::os::unix::fs::MetadataExt::uid(&meta) != me {
                    Err(format!("{shown} belongs to another user"))
                } else if meta.file_type().is_symlink() {
                    Ok(format!(
                        "{} is a symbolic link; its target's mode isn't checked",
                        path.display()
                    ))
                } else if mode & 0o077 != 0 {
                    Err(format!(
                        "{shown} can be used by other users; chmod go-rwx it (the daemon does at start)"
                    ))
                } else {
                    Ok(shown)
                };
                Some((name.to_owned(), result))
            })
            .collect()
    }
}

/// Removes group and other access from `path` if it is this user's directory (`dir`) or
/// regular file with one name, never through a link. Returns the new mode when it changed.
fn make_private(path: &Path, dir: bool) -> std::io::Result<Option<u32>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        // Missing, or a link (O_NOFOLLOW).
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = f.metadata()?;
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    let kind_ok = if dir {
        meta.is_dir()
    } else {
        meta.is_file() && meta.nlink() == 1
    };
    let mode = meta.permissions().mode();
    if meta.uid() != me || !kind_ok || mode & 0o077 == 0 {
        return Ok(None);
    }
    let wanted = mode & 0o7777 & !0o077;
    f.set_permissions(std::fs::Permissions::from_mode(wanted))?;
    Ok(Some(wanted))
}

/// Keeps the user's umask for programs the daemon starts, while its own files get 077.
static USER_UMASK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// Makes the files and directories this process creates private to the user (umask 077).
/// Programs started with `user_umask` get the umask the process started with.
pub fn private_umask() {
    // SAFETY: umask only swaps the process's mask.
    let old = unsafe { libc::umask(0o077) };
    let _ = USER_UMASK.compare_exchange(
        u32::MAX,
        u32::from(old),
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
    );
}

/// Gives a program the daemon starts (an agent, Git) the user's own umask, so the files it
/// makes in the user's projects get their usual modes.
pub fn user_umask(cmd: &mut tokio::process::Command) {
    let saved = USER_UMASK.load(std::sync::atomic::Ordering::SeqCst);
    if saved == u32::MAX {
        return;
    }
    let Ok(mask) = libc::mode_t::try_from(saved) else {
        return;
    };
    // SAFETY: the closure runs in the child between fork and exec, and only calls umask,
    // which is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            libc::umask(mask);
            Ok(())
        });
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

#[cfg(test)]
mod mode_tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn modes_of_earlier_versions_are_made_private_and_reported() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::under(root.path().join("home"));
        let set = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        std::fs::create_dir_all(&paths.logs).unwrap();
        set(&paths.data, 0o755);
        set(&paths.logs, 0o755);
        for p in paths.db_files() {
            std::fs::write(&p, "x").unwrap();
            set(&p, 0o644);
        }
        std::fs::write(&paths.config_file, "").unwrap();
        set(&paths.config_file, 0o644);
        std::fs::write(paths.data.join("host_sign.pem"), "k").unwrap();
        set(&paths.data.join("host_sign.pem"), 0o644);
        // A link is never followed or changed.
        let elsewhere = root.path().join("elsewhere");
        std::fs::write(&elsewhere, "").unwrap();
        set(&elsewhere, 0o644);
        let report = paths.mode_report(true);
        let failed: Vec<_> = report
            .iter()
            .filter(|(_, r)| r.is_err())
            .map(|(n, _)| n.as_str())
            .collect();
        assert_eq!(
            failed,
            [
                "data directory",
                "config file",
                "log directory",
                "database",
                "database WAL",
                "database shared memory",
                "host signing key"
            ]
        );
        paths.fix_modes();
        assert_eq!(mode(&paths.data), 0o700);
        assert_eq!(mode(&paths.logs), 0o700);
        assert_eq!(mode(&paths.config_file), 0o600);
        for p in paths.db_files() {
            assert_eq!(mode(&p), 0o600);
        }
        assert_eq!(mode(&paths.data.join("host_sign.pem")), 0o600);
        assert!(paths.mode_report(true).iter().all(|(_, r)| r.is_ok()));
        // A config file given by DENREI_CONFIG that is a link: left alone.
        let linked = Paths {
            config_file: root.path().join("link.toml"),
            config_dir_is_own: false,
            ..paths.clone()
        };
        std::os::unix::fs::symlink(&elsewhere, &linked.config_file).unwrap();
        linked.fix_modes();
        assert_eq!(mode(&elsewhere), 0o644);
        assert!(
            !linked
                .private_items(false)
                .iter()
                .any(|(n, _, _)| *n == "config directory")
        );
    }

    #[test]
    fn programs_the_daemon_starts_get_the_users_umask() {
        // The mask saved by `private_umask`, set here without changing this process's.
        USER_UMASK.store(0o022, std::sync::atomic::Ordering::SeqCst);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt.block_on(async {
            let mut cmd = tokio::process::Command::new("/bin/sh");
            cmd.args(["-c", "umask"]);
            user_umask(&mut cmd);
            cmd.output().await.unwrap()
        });
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0022");
    }

    #[test]
    fn only_own_directories_and_single_files_are_changed() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("f");
        std::fs::write(&file, "").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        // A second name: left alone.
        std::fs::hard_link(&file, root.path().join("g")).unwrap();
        assert_eq!(make_private(&file, false).unwrap(), None);
        std::fs::remove_file(root.path().join("g")).unwrap();
        // A directory where a file is expected: left alone.
        let d = root.path().join("d");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(make_private(&d, false).unwrap(), None);
        assert_eq!(make_private(&d, true).unwrap(), Some(0o700));
        // A file with the setgid bit keeps it, and the owner's bits.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o2754)).unwrap();
        assert_eq!(make_private(&file, false).unwrap(), Some(0o2700));
        assert_eq!(
            make_private(&root.path().join("missing"), false).unwrap(),
            None
        );
    }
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
