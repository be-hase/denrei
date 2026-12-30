//! What a device's video is, from `denrei-video` (docs/spec/02-agent-adapters.md#videos): a small
//! program next to this one in Denrei for Mac, which reads it with what macOS has. Blocking: call
//! it off the engine lock.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

/// The program's name, next to the daemon's own.
const TOOL: &str = "denrei-video";
/// The most it may answer: a few sheets of at most about a megabyte.
const MAX_ANSWER: u64 = 32 * 1024 * 1024;
/// The most sheets taken, and their most bytes together.
const MAX_SHEETS: usize = 6;
const MAX_STILLS: usize = 8 * 1024 * 1024;

/// A video as it is shown, and what it looks like.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub width: u32,
    pub height: u32,
    /// At least one.
    pub seconds: u32,
    /// Its first still, JPEG.
    pub first: Vec<u8>,
    /// Its stills in order, a few on each sheet with their times, JPEG.
    pub sheets: Vec<Vec<u8>>,
}

#[derive(Deserialize)]
struct Answer {
    width: u32,
    height: u32,
    seconds: f64,
    first: String,
    sheets: Vec<Sheet>,
}

#[derive(Deserialize)]
struct Sheet {
    jpeg: String,
}

/// The program, where this daemon has one.
pub fn tool() -> Option<PathBuf> {
    let own = std::env::current_exe().ok()?.canonicalize().ok()?;
    let tool = own.with_file_name(TOOL);
    let runs =
        std::fs::metadata(&tool).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    runs.then_some(tool)
}

/// Looks at `file`: `Ok(None)` when it is no video that can be read. The program ends by itself
/// when it takes too long.
pub fn look(tool: &Path, file: &Path) -> std::io::Result<Option<Look>> {
    let mut child = Command::new(tool)
        .arg(file)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut out = Vec::new();
    let read = match child.stdout.take() {
        Some(stdout) => stdout.take(MAX_ANSWER + 1).read_to_end(&mut out),
        None => Ok(0),
    };
    if read.is_err() || out.len() as u64 > MAX_ANSWER {
        let _ = child.kill();
        let _ = child.wait();
        return read.map(|_| None);
    }
    if !child.wait()?.success() {
        return Ok(None);
    }
    Ok(parse(&out))
}

fn parse(out: &[u8]) -> Option<Look> {
    let answer: Answer = serde_json::from_slice(out).ok()?;
    let jpeg = |b: &String| data_encoding::BASE64.decode(b.as_bytes()).ok();
    let side = 1..=crate::attach::MAX_SIDE;
    if !side.contains(&answer.width)
        || !side.contains(&answer.height)
        || !answer.seconds.is_finite()
        || answer.seconds <= 0.0
        || answer.sheets.is_empty()
        || answer.sheets.len() > MAX_SHEETS
    {
        return None;
    }
    let sheets: Vec<Vec<u8>> = answer
        .sheets
        .iter()
        .map(|s| jpeg(&s.jpeg))
        .collect::<Option<_>>()?;
    if sheets.iter().map(Vec::len).sum::<usize>() > MAX_STILLS {
        return None;
    }
    Some(Look {
        width: answer.width,
        height: answer.height,
        seconds: (answer.seconds.round() as u32).max(1),
        first: jpeg(&answer.first)?,
        sheets,
    })
}

/// `m:ss`
pub fn written(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}
