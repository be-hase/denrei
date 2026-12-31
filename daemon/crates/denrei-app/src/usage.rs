//! What a Mac's page shows of how much of the Mac is in use (`host.usage`).

use serde::{Deserialize, Serialize};

/// A `host.usage` result's data. What an app shows needs nothing else of it.
#[derive(Deserialize)]
pub(crate) struct Usage {
    #[serde(default)]
    cpu: Option<f64>,
    memory: Memory,
    #[serde(default)]
    disk: Option<Disk>,
}

#[derive(Deserialize)]
struct Memory {
    used: u64,
    total: u64,
}

#[derive(Deserialize)]
struct Disk {
    free: u64,
    total: u64,
}

/// Percentages, and sizes as they are written.
#[derive(Serialize)]
pub(crate) struct Shown {
    cpu: Option<u8>,
    memory: ShownMemory,
    disk: Option<ShownDisk>,
    /// After how many milliseconds to ask again.
    again: u32,
}

#[derive(Serialize)]
struct ShownMemory {
    percent: u8,
    /// `10.9 / 16 GB`.
    of: String,
}

#[derive(Serialize)]
struct ShownDisk {
    percent: u8,
    /// `95 GB`.
    free: String,
    /// It is almost full.
    low: bool,
}

/// How often a page that is open asks.
const EVERY: u32 = 2000;
/// The Mac counts the CPU's use from one question to the next: the second comes soon.
const SOON: u32 = 500;
/// A disk with less of it free than this is almost full.
const LOW: f64 = 0.05;

pub(crate) fn shown(usage: &Usage) -> Shown {
    let Memory { used, total } = usage.memory;
    Shown {
        cpu: usage.cpu.map(percent),
        memory: ShownMemory {
            percent: percent(share(used, total)),
            of: format!("{} / {} GB", gib(used), gib(total)),
        },
        disk: usage.disk.as_ref().map(|&Disk { free, total }| {
            let left = share(free, total);
            ShownDisk {
                percent: percent(1.0 - left),
                free: size(free),
                low: left < LOW,
            }
        }),
        again: if usage.cpu.is_some() { EVERY } else { SOON },
    }
}

fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    part as f64 / whole as f64
}

fn percent(share: f64) -> u8 {
    (share.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// Memory is counted in powers of 2, as macOS writes it: a Mac with 16 GB has 2^34 bytes.
fn gib(bytes: u64) -> String {
    short(bytes as f64 / f64::from(1 << 30))
}

/// Disks are counted in powers of 10, as macOS writes them.
fn size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 999.5 {
        format!("{} TB", short(gb / 1000.0))
    } else if gb >= 9.95 {
        format!("{gb:.0} GB")
    } else {
        format!("{} GB", short(gb))
    }
}

/// With one decimal, unless that is 0.
fn short(number: f64) -> String {
    let text = format!("{number:.1}");
    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn of(usage: Value) -> Value {
        serde_json::to_value(shown(&serde_json::from_value(usage).unwrap())).unwrap()
    }

    #[test]
    fn a_macs_use_in_percentages_and_sizes() {
        let memory = json!({"used": 11_703_000_000_u64, "total": 17_179_869_184_u64});
        assert_eq!(
            of(
                json!({"cpu": 0.244, "memory": memory, "disk": {"free": 95_400_000_000_u64, "total": 494_384_795_648_u64}})
            ),
            json!({
                "cpu": 24,
                "memory": {"percent": 68, "of": "10.9 / 16 GB"},
                "disk": {"percent": 81, "free": "95 GB", "low": false},
                "again": 2000,
            })
        );
        // The first answer has no use of the CPU, and a disk may not be readable.
        assert_eq!(
            of(json!({"memory": memory})),
            json!({"cpu": null, "memory": {"percent": 68, "of": "10.9 / 16 GB"}, "disk": null, "again": 500})
        );
    }

    #[test]
    fn a_disk_is_low_with_little_of_it_free() {
        let disk = |free: u64, total: u64| {
            let shown = of(
                json!({"memory": {"used": 0, "total": 0}, "disk": {"free": free, "total": total}}),
            );
            let disk = &shown["disk"];
            (
                disk["free"].as_str().unwrap().to_owned(),
                disk["low"].as_bool().unwrap(),
            )
        };
        let is = |free: &str, low: bool| (free.to_owned(), low);
        assert_eq!(disk(9_000_000_000, 494_000_000_000), is("9 GB", true));
        assert_eq!(disk(3_260_000_000, 494_000_000_000), is("3.3 GB", true));
        assert_eq!(disk(25_000_000_000, 494_000_000_000), is("25 GB", false));
        assert_eq!(
            disk(1_240_000_000_000, 2_000_000_000_000),
            is("1.2 TB", false)
        );
    }
}
