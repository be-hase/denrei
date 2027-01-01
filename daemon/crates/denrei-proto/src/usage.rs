//! How much of the Mac is in use (`host.usage`, docs/spec/05-protocol.md#hostusage).

use serde::{Deserialize, Serialize};

/// The `data` of a `host.usage` result. Sizes are in bytes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    /// The share of the CPU, all cores together, in use since the last question: 0 to 1. Absent
    /// from the first answer after a while without a question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f64>,
    pub memory: MemoryUsage,
    /// Of the volume the system is on. Absent when it can't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskUsage>,
    /// Absent on a Mac without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery: Option<BatteryUsage>,
}

/// `used` is what Activity Monitor calls Memory Used: that of apps, wired and compressed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryUsage {
    pub used: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiskUsage {
    pub free: u64,
    pub total: u64,
}

/// The battery in the Mac.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct BatteryUsage {
    /// How full it is: 0 to 1.
    pub charge: f64,
    /// The Mac runs on its power adapter.
    pub plugged_in: bool,
    /// It is being charged. One that is full, or held below that by macOS, isn't.
    pub charging: bool,
}
