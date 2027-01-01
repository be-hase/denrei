//! How much of the Mac is in use (`host.usage`, docs/spec/05-protocol.md#hostusage). It is
//! measured only when a device asks: nothing runs between.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use denrei_proto::{BatteryUsage, DiskUsage, MemoryUsage, Usage};
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

/// The CPU's use is that since the last question, of whichever device. After this long without
/// one, it starts over: a mean of the whole time since would say little of what goes on.
const STALE: Duration = Duration::from_secs(10);

/// What the CPU's use is counted from.
struct Meter {
    system: System,
    began: Instant,
    asked: Instant,
}

static METER: Mutex<Option<Meter>> = Mutex::new(None);

/// The Mac's use at this moment. `None` when the system doesn't say.
pub fn now() -> Option<Usage> {
    let (disk, battery) = (disk(), battery());
    let used = read(&mut METER.lock().unwrap_or_else(|e| e.into_inner()))?;
    Some(Usage {
        disk,
        battery,
        ..used
    })
}

/// All but the disk and the battery.
fn read(kept: &mut Option<Meter>) -> Option<Usage> {
    if kept.as_ref().is_none_or(|m| m.asked.elapsed() > STALE) {
        let mut system = System::new().ok()?;
        system.refresh_cpu_usage();
        let now = Instant::now();
        *kept = Some(Meter {
            system,
            began: now,
            asked: now,
        });
    }
    let meter = kept.as_mut()?;
    let system = &mut meter.system;
    let cpu = (meter.began.elapsed() >= MINIMUM_CPU_UPDATE_INTERVAL).then(|| {
        system.refresh_cpu_usage();
        let share = f64::from(system.global_cpu_usage()) / 100.0;
        (share.clamp(0.0, 1.0) * 1000.0).round() / 1000.0
    });
    system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
    meter.asked = Instant::now();
    Some(Usage {
        cpu,
        memory: MemoryUsage {
            used: system.used_memory().min(system.total_memory()),
            total: system.total_memory(),
        },
        disk: None,
        battery: None,
    })
}

/// The volume the system and the user's files are on. APFS volumes share the free space of
/// their container, so the root's is that of the user's too.
#[cfg(target_os = "macos")]
fn disk() -> Option<DiskUsage> {
    // SAFETY: `statfs` is plain data, valid when zeroed; the path is a C string, and the call
    // fills in the struct or fails.
    let on = unsafe {
        let mut on: libc::statfs = std::mem::zeroed();
        (libc::statfs(c"/".as_ptr(), &raw mut on) == 0).then_some(on)?
    };
    let size = u64::from(on.f_bsize);
    Some(DiskUsage {
        free: on.f_bavail.saturating_mul(size),
        total: on.f_blocks.saturating_mul(size),
    })
}

#[cfg(not(target_os = "macos"))]
fn disk() -> Option<DiskUsage> {
    None
}

/// The battery in the Mac: not one of a UPS or of a device connected to it.
#[cfg(target_os = "macos")]
fn battery() -> Option<BatteryUsage> {
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFString, CFType};
    use objc2_io_kit::{
        IOPSCopyPowerSourcesInfo, IOPSCopyPowerSourcesList, IOPSGetPowerSourceDescription,
    };

    let info = IOPSCopyPowerSourcesInfo()?;
    // SAFETY: `info` is what the function asks for.
    let sources = unsafe { IOPSCopyPowerSourcesList(Some(&info)) }?;
    // SAFETY: a list of power sources, each a CFType.
    let sources = unsafe { sources.cast_unchecked::<CFType>() };
    sources.iter().find_map(|source| {
        // SAFETY: `source` is of the list made from `info`.
        let about = unsafe { IOPSGetPowerSourceDescription(Some(&info), Some(&source)) }?;
        // SAFETY: its keys are strings (IOPSKeys.h), its values of several types.
        let about: &CFDictionary<CFString, CFType> = unsafe { about.cast_unchecked() };
        let value = |key: &'static str| about.get(&CFString::from_static_str(key));
        let text = |key| Some(value(key)?.downcast_ref::<CFString>()?.to_string());
        let number = |key| value(key)?.downcast_ref::<CFNumber>()?.as_f64();
        let is = |key| Some(value(key)?.downcast_ref::<CFBoolean>()?.as_bool());
        if text("Type")? != "InternalBattery" || is("Is Present") == Some(false) {
            return None;
        }
        let (charge, full) = (number("Current Capacity")?, number("Max Capacity")?);
        (full > 0.0).then(|| BatteryUsage {
            charge: (charge / full).clamp(0.0, 1.0),
            plugged_in: text("Power Source State").as_deref() == Some("AC Power"),
            charging: is("Is Charging").unwrap_or(false),
        })
    })
}

#[cfg(not(target_os = "macos"))]
fn battery() -> Option<BatteryUsage> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cpus_use_is_known_from_the_second_question_on() {
        let mut kept = None;
        let first = read(&mut kept).unwrap();
        assert_eq!(first.cpu, None);
        assert!(first.memory.used > 0 && first.memory.used <= first.memory.total);
        #[cfg(target_os = "macos")]
        {
            let disk = now().unwrap().disk.unwrap();
            assert!(disk.free <= disk.total && disk.total > 0);
            // A Mac may have none.
            if let Some(battery) = battery() {
                assert!((0.0..=1.0).contains(&battery.charge));
                assert!(battery.plugged_in || !battery.charging);
            }
        }
        std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
        assert!((0.0..=1.0).contains(&read(&mut kept).unwrap().cpu.unwrap()));
        // Asked again after a while, it starts over.
        kept.as_mut().unwrap().asked -= STALE + Duration::from_secs(1);
        assert_eq!(read(&mut kept).unwrap().cpu, None);
    }
}
