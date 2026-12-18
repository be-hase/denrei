//! The C ABI (`include/denrei_rtc.h`), for the iOS app.
//!
//! Instances and attempts are `uint64_t` ids, never pointers, and never reused within the
//! process. A process-wide table maps instance ids to their shared state: every call looks
//! the id up and clones the `Arc` under the table lock, then releases the lock. `denrei_rtc_free`
//! removes the entry and sets `closing`, so a call that races it either finds no entry or runs
//! against a closing instance; both return `DENREI_RTC_CLOSED`. No pointer from the caller is
//! kept, and every input buffer is copied before the call returns. Panics are caught at every
//! entry and never unwind into the caller.

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use crate::worker::Shared;
use crate::{Config, Error, Event, EventKind, Ice, Reason, Role};

pub const DENREI_RTC_OK: i32 = 0;
pub const DENREI_RTC_CLOSED: i32 = -1;
pub const DENREI_RTC_BUSY: i32 = -2;
pub const DENREI_RTC_INVALID: i32 = -3;
pub const DENREI_RTC_REFUSED: i32 = -4;
pub const DENREI_RTC_POISONED: i32 = -5;

pub const DENREI_RTC_ROLE_DEVICE: i32 = 0;
pub const DENREI_RTC_ROLE_HOST: i32 = 1;

pub const DENREI_RTC_EVENT_GATHERED: i32 = 1;
pub const DENREI_RTC_EVENT_OPEN: i32 = 2;
pub const DENREI_RTC_EVENT_FRAME: i32 = 3;
pub const DENREI_RTC_EVENT_WRITTEN: i32 = 4;
pub const DENREI_RTC_EVENT_CLOSED: i32 = 5;
pub const DENREI_RTC_EVENT_RELEASED: i32 = 6;

pub const DENREI_RTC_REASON_NONE: i32 = 0;
pub const DENREI_RTC_REASON_NOT_CONNECTED: i32 = 1;
pub const DENREI_RTC_REASON_FINGERPRINT: i32 = 2;
pub const DENREI_RTC_REASON_DISCONNECTED: i32 = 3;
pub const DENREI_RTC_REASON_PEER_CLOSED: i32 = 4;
pub const DENREI_RTC_REASON_PROTOCOL: i32 = 5;
pub const DENREI_RTC_REASON_FLOODING: i32 = 6;
pub const DENREI_RTC_REASON_SEND_QUEUE_FULL: i32 = 7;
pub const DENREI_RTC_REASON_NO_CANDIDATES: i32 = 8;
pub const DENREI_RTC_REASON_INTERNAL: i32 = 9;
pub const DENREI_RTC_REASON_LOCAL: i32 = 10;

/// One event, valid only during the callback.
#[repr(C)]
pub struct DenreiRtcEvent {
    pub instance: u64,
    pub attempt: u64,
    pub kind: i32,
    pub reason: i32,
    /// `written`: the number of frames written.
    pub value: u64,
    /// `gathered`: the `ice` JSON; `open`: the path; `frame`: the payload; `closed`: the
    /// detail (UTF-8).
    pub bytes: *const u8,
    pub len: usize,
}

pub type DenreiRtcCallback =
    unsafe extern "C" fn(context: *mut c_void, event: *const DenreiRtcEvent);

static TABLE: LazyLock<Mutex<HashMap<u64, Arc<Shared>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

fn table() -> std::sync::MutexGuard<'static, HashMap<u64, Arc<Shared>>> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

fn lookup(id: u64) -> Option<Arc<Shared>> {
    table().get(&id).cloned()
}

fn code(r: Result<(), Error>) -> i32 {
    match r {
        Ok(()) => DENREI_RTC_OK,
        Err(Error::Closed) => DENREI_RTC_CLOSED,
        Err(Error::Busy) => DENREI_RTC_BUSY,
        Err(Error::Invalid) => DENREI_RTC_INVALID,
        Err(Error::Refused) => DENREI_RTC_REFUSED,
        Err(Error::Poisoned) => DENREI_RTC_POISONED,
    }
}

fn reason_code(r: Reason) -> i32 {
    match r {
        Reason::NotConnected => DENREI_RTC_REASON_NOT_CONNECTED,
        Reason::Fingerprint => DENREI_RTC_REASON_FINGERPRINT,
        Reason::Disconnected => DENREI_RTC_REASON_DISCONNECTED,
        Reason::PeerClosed => DENREI_RTC_REASON_PEER_CLOSED,
        Reason::Protocol => DENREI_RTC_REASON_PROTOCOL,
        Reason::Flooding => DENREI_RTC_REASON_FLOODING,
        Reason::SendQueueFull => DENREI_RTC_REASON_SEND_QUEUE_FULL,
        Reason::NoCandidates => DENREI_RTC_REASON_NO_CANDIDATES,
        Reason::Internal => DENREI_RTC_REASON_INTERNAL,
        Reason::Local => DENREI_RTC_REASON_LOCAL,
    }
}

/// Runs an entry point; a panic becomes `on_panic`.
fn guard<T>(on_panic: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(on_panic)
}

/// Copies a caller buffer. Null with a zero length is an empty buffer.
///
/// # Safety
/// `ptr` must be valid for `len` bytes, or null with `len` 0.
unsafe fn copy(ptr: *const u8, len: usize) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees `ptr` is valid for `len` bytes during the call.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
}

/// The caller's context pointer, passed back to the callback and never dereferenced here.
struct Context(*mut c_void);
// SAFETY: the pointer is only handed back to the caller's callback, on the instance's thread.
unsafe impl Send for Context {}

fn deliver(cb: DenreiRtcCallback, ctx: &Context, instance: u64, e: &Event) {
    let (kind, reason, value, bytes): (i32, i32, u64, &[u8]) = match &e.kind {
        EventKind::Gathered(ice) => (DENREI_RTC_EVENT_GATHERED, 0, 0, ice.as_bytes()),
        EventKind::Open(path) => (DENREI_RTC_EVENT_OPEN, 0, 0, path.as_bytes()),
        EventKind::Frame(f) => (DENREI_RTC_EVENT_FRAME, 0, 0, f),
        EventKind::Written(n) => (DENREI_RTC_EVENT_WRITTEN, 0, *n, &[]),
        EventKind::Closed { reason, detail } => (
            DENREI_RTC_EVENT_CLOSED,
            reason_code(*reason),
            0,
            detail.as_bytes(),
        ),
        EventKind::Released => (DENREI_RTC_EVENT_RELEASED, 0, 0, &[]),
    };
    let ev = DenreiRtcEvent {
        instance,
        attempt: e.attempt,
        kind,
        reason,
        value,
        bytes: bytes.as_ptr(),
        len: bytes.len(),
    };
    // SAFETY: the callback and context come from `denrei_rtc_new`; `ev` lives for the call.
    unsafe { cb(ctx.0, &ev) };
}

fn start(config: Config, cb: DenreiRtcCallback, context: *mut c_void) -> Option<u64> {
    let id = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
    let ctx = Context(context);
    let sink = Box::new(move |e: Event| deliver(cb, &ctx, id, &e));
    let shared = crate::worker::spawn(config, sink).ok()?;
    table().insert(id, shared);
    Some(id)
}

/// Starts an instance. `config` is JSON (`{"stun": [...], "interfaces": [...],
/// "port_mapping": true}`, all optional). Returns the instance id, or 0 if the configuration is invalid, the callback is
/// missing or the thread can't start.
///
/// # Safety
/// `config` must be valid for `config_len` bytes. `callback` is called on the instance's
/// thread with `context` until, and including, the `released` event.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_rtc_new(
    config: *const u8,
    config_len: usize,
    callback: Option<DenreiRtcCallback>,
    context: *mut c_void,
) -> u64 {
    guard(0, || {
        let Some(cb) = callback else { return 0 };
        // SAFETY: forwarded from the caller.
        let Some(json) = (unsafe { copy(config, config_len) }) else {
            return 0;
        };
        let json = if json.is_empty() {
            b"{}".to_vec()
        } else {
            json
        };
        let Ok(config) = Config::from_json(&json) else {
            return 0;
        };
        start(config, cb, context).unwrap_or(0)
    })
}

/// Starts an attempt; its id is written to `out_attempt` before any event for it.
///
/// # Safety
/// `out_attempt` must be valid for a write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_rtc_begin(
    instance: u64,
    role: i32,
    open_within_ms: u32,
    out_attempt: *mut u64,
) -> i32 {
    guard(DENREI_RTC_POISONED, || {
        let Some(s) = lookup(instance) else {
            return DENREI_RTC_CLOSED;
        };
        let role = match role {
            DENREI_RTC_ROLE_DEVICE => Role::Device,
            DENREI_RTC_ROLE_HOST => Role::Host,
            _ => return DENREI_RTC_INVALID,
        };
        if out_attempt.is_null() {
            return DENREI_RTC_INVALID;
        }
        let open_within = Duration::from_millis(open_within_ms.into());
        // The id is written before the thread may deliver any event for the attempt.
        // SAFETY: checked non-null; the caller guarantees it is writable.
        code(
            s.begin(role, open_within, |id| unsafe { out_attempt.write(id) })
                .map(|_| ()),
        )
    })
}

/// Applies the peer's `ice` JSON. `DENREI_RTC_INVALID` if it breaks the limits.
///
/// # Safety
/// `ice` must be valid for `ice_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_rtc_apply_remote(
    instance: u64,
    attempt: u64,
    ice: *const u8,
    ice_len: usize,
    open_within_ms: u32,
) -> i32 {
    guard(DENREI_RTC_POISONED, || {
        let Some(s) = lookup(instance) else {
            return DENREI_RTC_CLOSED;
        };
        // SAFETY: forwarded from the caller.
        let Some(bytes) = (unsafe { copy(ice, ice_len) }) else {
            return DENREI_RTC_INVALID;
        };
        let parsed = Ice::parse(&bytes);
        code(match parsed {
            Ok(ice) => s.apply_remote(attempt, &ice, Duration::from_millis(open_within_ms.into())),
            // Closing and unknown attempts answer `closed` before `invalid`.
            Err(_) => s.known(attempt).and(Err(Error::Invalid)),
        })
    })
}

/// Queues one frame payload (at most 512 KiB) on an open attempt.
///
/// # Safety
/// `frame` must be valid for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_rtc_send(
    instance: u64,
    attempt: u64,
    frame: *const u8,
    len: usize,
) -> i32 {
    guard(DENREI_RTC_POISONED, || {
        let Some(s) = lookup(instance) else {
            return DENREI_RTC_CLOSED;
        };
        if len > denrei_proto::local::MAX_FRAME {
            return DENREI_RTC_INVALID;
        }
        // SAFETY: forwarded from the caller.
        let Some(bytes) = (unsafe { copy(frame, len) }) else {
            return DENREI_RTC_INVALID;
        };
        code(s.send(attempt, bytes))
    })
}

/// The caller has taken the next `n` frames delivered on the attempt.
#[unsafe(no_mangle)]
pub extern "C" fn denrei_rtc_consumed(instance: u64, attempt: u64, n: u32) -> i32 {
    guard(DENREI_RTC_POISONED, || match lookup(instance) {
        Some(s) => code(s.consumed(attempt, n)),
        None => DENREI_RTC_CLOSED,
    })
}

/// Closes the attempt (`local`). Works when the command queue is full.
#[unsafe(no_mangle)]
pub extern "C" fn denrei_rtc_close(instance: u64, attempt: u64) -> i32 {
    guard(DENREI_RTC_POISONED, || match lookup(instance) {
        Some(s) => code(s.close(attempt)),
        None => DENREI_RTC_CLOSED,
    })
}

/// Interface names in the platform's order (a JSON array of strings), for later attempts.
///
/// # Safety
/// `names` must be valid for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_rtc_set_interfaces(
    instance: u64,
    names: *const u8,
    len: usize,
) -> i32 {
    guard(DENREI_RTC_POISONED, || {
        let Some(s) = lookup(instance) else {
            return DENREI_RTC_CLOSED;
        };
        // SAFETY: forwarded from the caller.
        let Some(bytes) = (unsafe { copy(names, len) }) else {
            return DENREI_RTC_INVALID;
        };
        let Ok(list) = serde_json::from_slice::<Vec<String>>(&bytes) else {
            return DENREI_RTC_INVALID;
        };
        code(s.set_interfaces(list))
    })
}

/// Removes the instance, closes its attempts (`local`) and stops its thread, which then
/// delivers `released`, the instance's last event. Returns at once, also from the callback.
#[unsafe(no_mangle)]
pub extern "C" fn denrei_rtc_free(instance: u64) -> i32 {
    guard(DENREI_RTC_POISONED, || {
        let mut t = table();
        let Some(s) = t.get(&instance) else {
            return DENREI_RTC_CLOSED;
        };
        // One cutoff: `closing` is set first, under the queue's lock, so a call that still
        // holds the instance is refused from the same moment as one that no longer finds it.
        s.shutdown();
        t.remove(&instance);
        DENREI_RTC_OK
    })
}

/// `denrei_rtc_new` with a configuration only tests can build.
#[cfg(test)]
pub(crate) fn new_for_tests(config: Config, cb: DenreiRtcCallback, context: *mut c_void) -> u64 {
    start(config, cb, context).unwrap()
}

#[cfg(test)]
#[path = "ffi_tests.rs"]
mod tests;
