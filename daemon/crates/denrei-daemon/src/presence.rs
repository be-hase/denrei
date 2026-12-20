//! Whether the user is at the Mac: the time since the last keyboard, mouse or trackpad input
//! in the login session (docs/spec/02-agent-adapters.md#claude-code). An approval in a turn
//! started at the PC waits for devices until the user touches the Mac.

use std::time::Duration;

/// How long ago the last input event was, or `None` where it can't be read.
pub fn since_last_input() -> Option<Duration> {
    // Tests never read it: input at the machine running them would change them.
    #[cfg(test)]
    return None;
    #[cfg(not(test))]
    read()
}

#[cfg(target_os = "macos")]
fn read() -> Option<Duration> {
    // CoreGraphics: the combined session state, any input event type. It needs no
    // permission, and counts input from every keyboard and pointing device.
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
    }
    const COMBINED_SESSION_STATE: i32 = 0;
    const ANY_INPUT_EVENT: u32 = !0;
    // SAFETY: a plain query with constant arguments, safe from any thread.
    let secs =
        unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT) };
    Duration::try_from_secs_f64(secs).ok()
}

#[cfg(not(target_os = "macos"))]
fn read() -> Option<Duration> {
    None
}

/// Whether there was input in the `open` that has passed since something began: the last
/// input is more recent than that start.
pub fn input_within(open: Duration, last_input: Option<Duration>) -> bool {
    last_input.is_some_and(|idle| idle < open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_counts_only_after_the_start() {
        let s = Duration::from_secs;
        assert!(input_within(s(10), Some(s(2))));
        assert!(!input_within(s(10), Some(s(12))), "before it began");
        assert!(
            input_within(s(10), Some(Duration::from_millis(9_900))),
            "just after"
        );
        assert!(!input_within(s(10), None), "unreadable");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn reads_the_idle_time() {
        // In a login session it reads; elsewhere (a build machine without one) it may not.
        if let Some(idle) = read() {
            assert!(idle < Duration::from_secs(365 * 24 * 3600));
        }
    }
}
