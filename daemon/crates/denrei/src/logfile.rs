//! The daemon's operational log, `daemon.jsonl` (docs/spec/09-setup-and-operations.md#logs):
//! one JSON object per line, written by the daemon next to its human-readable output on
//! stderr. It holds what the log events hold (never session content). When the file reaches
//! [`MAX_SIZE`] it moves to `daemon.jsonl.1`, replacing the one there.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

pub const FILE_NAME: &str = "daemon.jsonl";
/// Largest size of `daemon.jsonl` before it moves to `daemon.jsonl.1`.
pub const MAX_SIZE: u64 = 10 * 1024 * 1024;
/// Longest field value written, in characters.
const MAX_VALUE: usize = 2000;

struct Sink {
    path: PathBuf,
    file: File,
    size: u64,
    max: u64,
}

impl Sink {
    fn open(path: PathBuf, max: u64) -> std::io::Result<Self> {
        let file = open_append(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path,
            file,
            size,
            max,
        })
    }

    fn write_line(&mut self, line: &[u8]) {
        if self.size > 0 && self.size + line.len() as u64 > self.max {
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            // If moving fails, the file keeps growing rather than losing lines.
            if std::fs::rename(&self.path, &old).is_ok()
                && let Ok(f) = open_append(&self.path)
            {
                self.file = f;
                self.size = 0;
            }
        }
        if self.file.write_all(line).is_ok() {
            self.size += line.len() as u64;
        }
    }
}

fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

/// A layer that writes each event as a JSON line.
pub struct JsonLog {
    sink: Mutex<Sink>,
}

impl JsonLog {
    /// Opens (or creates) `daemon.jsonl` in `dir`.
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        Self::with_limit(dir, MAX_SIZE)
    }

    fn with_limit(dir: &Path, max: u64) -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        // The log directory is private; an existing one is made so at the daemon's start
        // (`Paths::fix_modes`).
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        Ok(Self {
            sink: Mutex::new(Sink::open(dir.join(FILE_NAME), max)?),
        })
    }
}

#[derive(Default)]
struct Fields(Map<String, Value>);

impl Fields {
    fn put(&mut self, field: &Field, value: Value) {
        self.0.insert(field.name().to_owned(), value);
    }
}

fn shortened(s: &str) -> String {
    if s.chars().count() <= MAX_VALUE {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(MAX_VALUE).collect();
        t.push('…');
        t
    }
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field, Value::String(shortened(&format!("{value:?}"))));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Value::String(shortened(value)));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, Value::Bool(value));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, value.into());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, value.into());
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field, value.into());
    }
}

impl<S: Subscriber> Layer<S> for JsonLog {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let meta = event.metadata();
        let mut obj = Map::new();
        obj.insert(
            "ts".into(),
            humantime::format_rfc3339_millis(std::time::SystemTime::now())
                .to_string()
                .into(),
        );
        obj.insert("level".into(), meta.level().as_str().to_lowercase().into());
        obj.insert("target".into(), meta.target().into());
        if let Some(message) = fields.0.remove("message") {
            obj.insert("msg".into(), message);
        }
        if !fields.0.is_empty() {
            obj.insert("fields".into(), Value::Object(fields.0));
        }
        let mut line = serde_json::to_vec(&Value::Object(obj)).unwrap_or_default();
        line.push(b'\n');
        self.sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_line(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn writes_json_lines_and_moves_a_full_file_aside() {
        let dir = tempfile::tempdir().unwrap();
        let layer = JsonLog::with_limit(dir.path(), 300).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(
                device = "phone",
                port = 4567u64,
                ok = true,
                "a device connected"
            );
            tracing::warn!("something odd");
        });
        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["level"], "info");
        assert_eq!(lines[0]["msg"], "a device connected");
        assert_eq!(
            lines[0]["fields"],
            serde_json::json!({"device": "phone", "port": 4567, "ok": true})
        );
        assert_eq!(lines[1]["level"], "warn");
        assert!(lines[1].get("fields").is_none());
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(dir.path().join(FILE_NAME))
                .unwrap()
                .permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);

        // Past the limit, the file moves aside and a new one starts.
        let layer = JsonLog::with_limit(dir.path(), 300).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..10 {
                tracing::info!(n = 1u64, "a line that fills the file");
            }
        });
        let current = std::fs::metadata(dir.path().join(FILE_NAME)).unwrap().len();
        let old = std::fs::metadata(dir.path().join("daemon.jsonl.1"))
            .unwrap()
            .len();
        assert!(current <= 300 && old <= 300, "{current} {old}");
        assert!(old > 0 && current > 0);
    }
}
