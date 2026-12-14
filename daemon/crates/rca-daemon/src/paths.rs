//! Filesystem locations. `RCA_HOME` moves everything (used by tests); `RCA_CONTROL_SOCK`
//! moves only the control socket.

use std::path::PathBuf;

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
        let paths = match std::env::var_os("RCA_HOME") {
            Some(home) => Self::under(PathBuf::from(home)),
            None => {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."));
                let (data, logs) = if cfg!(target_os = "macos") {
                    (
                        home.join("Library/Application Support/rca"),
                        home.join("Library/Logs/rca"),
                    )
                } else {
                    (home.join(".local/share/rca"), home.join(".local/state/rca"))
                };
                let config_file = std::env::var_os("RCA_CONFIG")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config/rca/config.toml"));
                Self {
                    socket: data.join("control.sock"),
                    db: data.join("rca.db"),
                    data,
                    config_file,
                    logs,
                }
            }
        };
        match std::env::var_os("RCA_CONTROL_SOCK") {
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
            db: root.join("rca.db"),
            config_file: root.join("config.toml"),
            logs: root.join("logs"),
            data: root,
        }
    }

    pub fn attachments(&self) -> PathBuf {
        self.data.join("attachments")
    }
}
