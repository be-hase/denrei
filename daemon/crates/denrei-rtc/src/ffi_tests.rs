//! The C ABI: the header, ids and lifetimes, and calls racing `denrei_rtc_free`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::tests::test_config;

const HEADER: &str = include_str!("../include/denrei_rtc.h");
/// How long a test waits for an event before it fails: well past every deadline, for a loaded
/// machine.
const EVENT_WAIT: Duration = Duration::from_secs(60);

/// One event as the callback saw it: attempt, kind, reason, value and the bytes, copied.
type Seen = (u64, i32, i32, u64, Vec<u8>);

/// What the callback saw.
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<Seen>>,
    cv: Condvar,
    /// Free the instance from the callback on the first event of this kind.
    free_on: Option<i32>,
    freed_from_callback: AtomicBool,
}

unsafe extern "C" fn record(context: *mut c_void, event: *const DenreiRtcEvent) {
    // SAFETY: the context is the `Recorder` the test passed, alive until `released`.
    let r = unsafe { &*(context as *const Recorder) };
    // SAFETY: valid for the call.
    let e = unsafe { &*event };
    let bytes = if e.len == 0 {
        Vec::new()
    } else {
        // SAFETY: valid for `len` bytes during the call.
        unsafe { std::slice::from_raw_parts(e.bytes, e.len) }.to_vec()
    };
    if r.free_on == Some(e.kind) && !r.freed_from_callback.swap(true, Ordering::SeqCst) {
        assert_eq!(denrei_rtc_free(e.instance), DENREI_RTC_OK);
    }
    let mut ev = r.events.lock().unwrap();
    ev.push((e.attempt, e.kind, e.reason, e.value, bytes));
    r.cv.notify_all();
}

/// A recorder handed to the ABI as a raw context, reclaimed after `released`.
struct Ctx(*const Recorder);

impl Ctx {
    fn new(r: Recorder) -> Ctx {
        Ctx(Arc::into_raw(Arc::new(r)))
    }

    fn ptr(&self) -> *mut c_void {
        self.0 as *mut c_void
    }

    fn get(&self) -> &Recorder {
        // SAFETY: the Arc is alive until `reclaim`.
        unsafe { &*self.0 }
    }

    /// Waits for an event matching `f` and returns its index.
    fn wait(&self, mut f: impl FnMut(&Seen) -> bool) -> usize {
        let r = self.get();
        let deadline = Instant::now() + EVENT_WAIT;
        let mut ev = r.events.lock().unwrap();
        loop {
            if let Some(i) = ev.iter().position(&mut f) {
                return i;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out");
            ev = r.cv.wait_timeout(ev, left).unwrap().0;
        }
    }

    fn released(&self) -> Vec<Seen> {
        self.wait(|e| e.1 == DENREI_RTC_EVENT_RELEASED);
        // Nothing may follow `released`.
        std::thread::sleep(Duration::from_millis(50));
        let ev = self.get().events.lock().unwrap().clone();
        assert_eq!(ev.last().unwrap().1, DENREI_RTC_EVENT_RELEASED);
        assert_eq!(
            ev.iter()
                .filter(|e| e.1 == DENREI_RTC_EVENT_RELEASED)
                .count(),
            1
        );
        ev
    }

    fn reclaim(self) {
        // SAFETY: from Arc::into_raw in `new`, after `released`.
        drop(unsafe { Arc::from_raw(self.0) });
    }
}

fn lo0_json() -> &'static [u8] {
    br#"{"stun": [], "interfaces": ["lo0"]}"#
}

fn begin(inst: u64, role: i32, ms: u32) -> (i32, u64) {
    let mut id = 0u64;
    // SAFETY: `id` is writable.
    let r = unsafe { denrei_rtc_begin(inst, role, ms, &mut id) };
    (r, id)
}

#[test]
fn header_matches_the_abi() {
    // Every #define, with its value.
    let consts: &[(&str, i32)] = &[
        ("DENREI_RTC_OK", DENREI_RTC_OK),
        ("DENREI_RTC_CLOSED", DENREI_RTC_CLOSED),
        ("DENREI_RTC_BUSY", DENREI_RTC_BUSY),
        ("DENREI_RTC_INVALID", DENREI_RTC_INVALID),
        ("DENREI_RTC_REFUSED", DENREI_RTC_REFUSED),
        ("DENREI_RTC_POISONED", DENREI_RTC_POISONED),
        ("DENREI_RTC_ROLE_DEVICE", DENREI_RTC_ROLE_DEVICE),
        ("DENREI_RTC_ROLE_HOST", DENREI_RTC_ROLE_HOST),
        ("DENREI_RTC_EVENT_GATHERED", DENREI_RTC_EVENT_GATHERED),
        ("DENREI_RTC_EVENT_OPEN", DENREI_RTC_EVENT_OPEN),
        ("DENREI_RTC_EVENT_FRAME", DENREI_RTC_EVENT_FRAME),
        ("DENREI_RTC_EVENT_WRITTEN", DENREI_RTC_EVENT_WRITTEN),
        ("DENREI_RTC_EVENT_CLOSED", DENREI_RTC_EVENT_CLOSED),
        ("DENREI_RTC_EVENT_RELEASED", DENREI_RTC_EVENT_RELEASED),
        ("DENREI_RTC_REASON_NONE", DENREI_RTC_REASON_NONE),
        (
            "DENREI_RTC_REASON_NOT_CONNECTED",
            DENREI_RTC_REASON_NOT_CONNECTED,
        ),
        (
            "DENREI_RTC_REASON_FINGERPRINT",
            DENREI_RTC_REASON_FINGERPRINT,
        ),
        (
            "DENREI_RTC_REASON_DISCONNECTED",
            DENREI_RTC_REASON_DISCONNECTED,
        ),
        (
            "DENREI_RTC_REASON_PEER_CLOSED",
            DENREI_RTC_REASON_PEER_CLOSED,
        ),
        ("DENREI_RTC_REASON_PROTOCOL", DENREI_RTC_REASON_PROTOCOL),
        ("DENREI_RTC_REASON_FLOODING", DENREI_RTC_REASON_FLOODING),
        (
            "DENREI_RTC_REASON_SEND_QUEUE_FULL",
            DENREI_RTC_REASON_SEND_QUEUE_FULL,
        ),
        (
            "DENREI_RTC_REASON_NO_CANDIDATES",
            DENREI_RTC_REASON_NO_CANDIDATES,
        ),
        ("DENREI_RTC_REASON_INTERNAL", DENREI_RTC_REASON_INTERNAL),
        ("DENREI_RTC_REASON_LOCAL", DENREI_RTC_REASON_LOCAL),
    ];
    let mut defined: HashMap<String, i32> = HashMap::new();
    for line in HEADER.lines() {
        let mut w = line.split_whitespace();
        if w.next() == Some("#define")
            && let (Some(name), Some(value)) = (w.next(), w.next())
            && name.starts_with("DENREI_RTC_")
        {
            defined.insert(name.into(), value.parse().expect(name));
        }
    }
    let expected: HashMap<String, i32> = consts.iter().map(|(n, v)| (n.to_string(), *v)).collect();
    assert_eq!(defined, expected);

    // Every prototype, as text, next to the Rust signature it must match.
    type New =
        unsafe extern "C" fn(*const u8, usize, Option<DenreiRtcCallback>, *mut c_void) -> u64;
    let _: New = denrei_rtc_new;
    let _: unsafe extern "C" fn(u64, i32, u32, *mut u64) -> i32 = denrei_rtc_begin;
    let _: unsafe extern "C" fn(u64, u64, *const u8, usize, u32) -> i32 = denrei_rtc_apply_remote;
    let _: unsafe extern "C" fn(u64, u64, *const u8, usize) -> i32 = denrei_rtc_send;
    let _: extern "C" fn(u64, u64, u32) -> i32 = denrei_rtc_consumed;
    let _: extern "C" fn(u64, u64) -> i32 = denrei_rtc_close;
    let _: unsafe extern "C" fn(u64, *const u8, usize) -> i32 = denrei_rtc_set_interfaces;
    let _: extern "C" fn(u64) -> i32 = denrei_rtc_free;
    let prototypes = [
        "uint64_t denrei_rtc_new(const uint8_t *config, size_t config_len, denrei_rtc_callback callback, void *context);",
        "int32_t denrei_rtc_begin(uint64_t instance, int32_t role, uint32_t open_within_ms, uint64_t *out_attempt);",
        "int32_t denrei_rtc_apply_remote(uint64_t instance, uint64_t attempt, const uint8_t *ice, size_t ice_len, uint32_t open_within_ms);",
        "int32_t denrei_rtc_send(uint64_t instance, uint64_t attempt, const uint8_t *frame, size_t len);",
        "int32_t denrei_rtc_consumed(uint64_t instance, uint64_t attempt, uint32_t n);",
        "int32_t denrei_rtc_close(uint64_t instance, uint64_t attempt);",
        "int32_t denrei_rtc_set_interfaces(uint64_t instance, const uint8_t *names, size_t len);",
        "int32_t denrei_rtc_free(uint64_t instance);",
    ];
    let declared: Vec<&str> = HEADER
        .lines()
        .filter(|l| l.contains(" denrei_rtc_") && l.ends_with(");") && !l.starts_with("typedef"))
        .collect();
    assert_eq!(declared, prototypes);

    // The event struct and the callback type, and the Rust layout they describe.
    let body: String = HEADER
        .split("typedef struct denrei_rtc_event {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        body,
        "uint64_t instance; uint64_t attempt; int32_t kind; int32_t reason; uint64_t value; const uint8_t *bytes; size_t len;"
    );
    assert!(HEADER.contains(
        "typedef void (*denrei_rtc_callback)(void *context, const denrei_rtc_event *event);"
    ));
    let _: unsafe extern "C" fn(*mut c_void, *const DenreiRtcEvent) = record;
    use std::mem::{offset_of, size_of};
    assert_eq!(
        [
            offset_of!(DenreiRtcEvent, instance),
            offset_of!(DenreiRtcEvent, attempt),
            offset_of!(DenreiRtcEvent, kind),
            offset_of!(DenreiRtcEvent, reason),
            offset_of!(DenreiRtcEvent, value),
            offset_of!(DenreiRtcEvent, bytes),
            offset_of!(DenreiRtcEvent, len),
            size_of::<DenreiRtcEvent>(),
        ],
        [0, 8, 16, 20, 24, 32, 40, 48]
    );
}

#[test]
fn an_attempt_through_the_abi() {
    let dc = Ctx::new(Recorder::default());
    let hc = Ctx::new(Recorder::default());
    let dev = new_for_tests(test_config(), record, dc.ptr());
    let host = new_for_tests(test_config(), record, hc.ptr());
    let (r, d) = begin(dev, DENREI_RTC_ROLE_DEVICE, 10_000);
    assert_eq!(r, DENREI_RTC_OK);
    let i = dc.wait(|e| e.0 == d && e.1 == DENREI_RTC_EVENT_GATHERED);
    let offer = dc.get().events.lock().unwrap()[i].4.clone();
    let (r, h) = begin(host, DENREI_RTC_ROLE_HOST, 10_000);
    assert_eq!(r, DENREI_RTC_OK);
    assert_ne!(d, h, "ids are never reused");
    // SAFETY: valid buffers.
    unsafe {
        assert_eq!(
            denrei_rtc_apply_remote(host, h, offer.as_ptr(), offer.len(), 10_000),
            DENREI_RTC_OK
        );
        assert_eq!(
            denrei_rtc_apply_remote(host, h, offer.as_ptr(), offer.len(), 10_000),
            DENREI_RTC_REFUSED
        );
    }
    let i = hc.wait(|e| e.0 == h && e.1 == DENREI_RTC_EVENT_GATHERED);
    let answer = hc.get().events.lock().unwrap()[i].4.clone();
    // SAFETY: valid buffers.
    unsafe {
        assert_eq!(
            denrei_rtc_apply_remote(dev, d, b"{}".as_ptr(), 2, 10_000),
            DENREI_RTC_INVALID
        );
        assert_eq!(
            denrei_rtc_send(dev, d, b"x".as_ptr(), 1),
            DENREI_RTC_REFUSED,
            "not open yet"
        );
        assert_eq!(
            denrei_rtc_apply_remote(dev, d, answer.as_ptr(), answer.len(), 10_000),
            DENREI_RTC_OK
        );
    }
    dc.wait(|e| e.0 == d && e.1 == DENREI_RTC_EVENT_OPEN);
    hc.wait(|e| e.0 == h && e.1 == DENREI_RTC_EVENT_OPEN);
    // SAFETY: valid buffers.
    unsafe {
        assert_eq!(denrei_rtc_send(dev, d, b"m1".as_ptr(), 2), DENREI_RTC_OK);
        assert_eq!(denrei_rtc_send(dev, d, std::ptr::null(), 0), DENREI_RTC_OK);
        assert_eq!(
            denrei_rtc_send(dev, d, std::ptr::null(), 1),
            DENREI_RTC_INVALID
        );
        let big = vec![0u8; 512 * 1024 + 1];
        assert_eq!(
            denrei_rtc_send(dev, d, big.as_ptr(), big.len()),
            DENREI_RTC_INVALID
        );
    }
    let i = hc.wait(|e| e.0 == h && e.1 == DENREI_RTC_EVENT_FRAME);
    assert_eq!(hc.get().events.lock().unwrap()[i].4, b"m1");
    hc.wait(|e| e.0 == h && e.1 == DENREI_RTC_EVENT_FRAME && e.4.is_empty());
    assert_eq!(denrei_rtc_consumed(host, h, 2), DENREI_RTC_OK);
    dc.wait(|e| e.0 == d && e.1 == DENREI_RTC_EVENT_WRITTEN && e.3 == 2);
    assert_eq!(denrei_rtc_close(dev, d), DENREI_RTC_OK);
    dc.wait(|e| e.0 == d && e.1 == DENREI_RTC_EVENT_CLOSED && e.2 == DENREI_RTC_REASON_LOCAL);
    hc.wait(|e| e.0 == h && e.1 == DENREI_RTC_EVENT_CLOSED && e.2 == DENREI_RTC_REASON_PEER_CLOSED);
    assert_eq!(denrei_rtc_close(dev, d), DENREI_RTC_CLOSED);
    assert_eq!(denrei_rtc_free(dev), DENREI_RTC_OK);
    assert_eq!(denrei_rtc_free(host), DENREI_RTC_OK);
    dc.released();
    hc.released();
    dc.reclaim();
    hc.reclaim();
}

#[test]
fn free_from_the_callback_and_calls_after_free() {
    let c = Ctx::new(Recorder {
        free_on: Some(DENREI_RTC_EVENT_CLOSED),
        ..Default::default()
    });
    let json = lo0_json();
    // SAFETY: valid buffer; the context outlives the instance.
    let inst = unsafe { denrei_rtc_new(json.as_ptr(), json.len(), Some(record), c.ptr()) };
    assert_ne!(inst, 0);
    // Loopback is not usable outside tests: the attempt closes at once, and the callback frees
    // the instance from inside.
    let (r, a) = begin(inst, DENREI_RTC_ROLE_DEVICE, 1000);
    assert_eq!(r, DENREI_RTC_OK);
    let ev = c.released();
    assert!(c.get().freed_from_callback.load(Ordering::SeqCst));
    assert_eq!(ev[0].0, a);
    assert_eq!(ev[0].1, DENREI_RTC_EVENT_CLOSED);
    assert_eq!(ev[0].2, DENREI_RTC_REASON_NO_CANDIDATES);
    assert_eq!(ev.last().unwrap().0, 0);
    // Every call on the freed id is `closed`; ids are not reused.
    assert_eq!(
        begin(inst, DENREI_RTC_ROLE_DEVICE, 1000).0,
        DENREI_RTC_CLOSED
    );
    // SAFETY: valid buffers.
    unsafe {
        assert_eq!(
            denrei_rtc_apply_remote(inst, a, b"{}".as_ptr(), 2, 1),
            DENREI_RTC_CLOSED
        );
        assert_eq!(
            denrei_rtc_send(inst, a, b"x".as_ptr(), 1),
            DENREI_RTC_CLOSED
        );
        assert_eq!(
            denrei_rtc_set_interfaces(inst, b"[]".as_ptr(), 2),
            DENREI_RTC_CLOSED
        );
    }
    assert_eq!(denrei_rtc_consumed(inst, a, 1), DENREI_RTC_CLOSED);
    assert_eq!(denrei_rtc_close(inst, a), DENREI_RTC_CLOSED);
    assert_eq!(denrei_rtc_free(inst), DENREI_RTC_CLOSED);
    assert_eq!(denrei_rtc_free(0), DENREI_RTC_CLOSED);
    assert_eq!(denrei_rtc_close(u64::MAX, 1), DENREI_RTC_CLOSED);
    c.reclaim();
}

#[test]
fn bad_arguments() {
    let c = Ctx::new(Recorder::default());
    // SAFETY: valid buffers.
    unsafe {
        assert_eq!(denrei_rtc_new(b"{}".as_ptr(), 2, None, c.ptr()), 0);
        assert_eq!(denrei_rtc_new(b"{".as_ptr(), 1, Some(record), c.ptr()), 0);
        assert_eq!(
            denrei_rtc_new(std::ptr::null(), 3, Some(record), c.ptr()),
            0
        );
        let test_only = br#"{"allow_unsignaled_classes_for_tests": true}"#;
        assert_eq!(
            denrei_rtc_new(test_only.as_ptr(), test_only.len(), Some(record), c.ptr()),
            0
        );
    }
    // SAFETY: an empty configuration is `{}`.
    let inst = unsafe { denrei_rtc_new(std::ptr::null(), 0, Some(record), c.ptr()) };
    assert_ne!(inst, 0);
    // SAFETY: deliberately null output pointer: refused, not written.
    unsafe {
        assert_eq!(
            denrei_rtc_begin(inst, DENREI_RTC_ROLE_DEVICE, 1, std::ptr::null_mut()),
            DENREI_RTC_INVALID
        );
        assert_eq!(
            denrei_rtc_set_interfaces(inst, b"[1]".as_ptr(), 3),
            DENREI_RTC_INVALID
        );
        let names = br#"["en0", "pdp_ip0"]"#;
        assert_eq!(
            denrei_rtc_set_interfaces(inst, names.as_ptr(), names.len()),
            DENREI_RTC_OK
        );
    }
    assert_eq!(begin(inst, 7, 1).0, DENREI_RTC_INVALID);
    assert_eq!(denrei_rtc_free(inst), DENREI_RTC_OK);
    c.released();
    c.reclaim();
}

#[test]
fn calls_racing_free() {
    for round in 0..20 {
        let c = Ctx::new(Recorder::default());
        let json = lo0_json();
        // SAFETY: valid buffer; the context outlives the instance.
        let inst = unsafe { denrei_rtc_new(json.as_ptr(), json.len(), Some(record), c.ptr()) };
        let begun = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let last = Arc::new(AtomicU64::new(0));
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let (begun, stop, last) = (begun.clone(), stop.clone(), last.clone());
                std::thread::spawn(move || {
                    let allowed = [
                        DENREI_RTC_OK,
                        DENREI_RTC_CLOSED,
                        DENREI_RTC_BUSY,
                        DENREI_RTC_REFUSED,
                    ];
                    while !stop.load(Ordering::SeqCst) {
                        let (r, a) = begin(inst, DENREI_RTC_ROLE_DEVICE, 1000);
                        assert!(allowed.contains(&r), "begin {r}");
                        if r == DENREI_RTC_OK {
                            begun.lock().unwrap().push(a);
                            last.store(a, Ordering::SeqCst);
                        }
                        let a = last.load(Ordering::SeqCst);
                        // SAFETY: valid buffers.
                        let s = unsafe { denrei_rtc_send(inst, a, b"x".as_ptr(), 1) };
                        assert!(allowed.contains(&s), "send {s}");
                        let n = denrei_rtc_consumed(inst, a, 1);
                        assert!(allowed.contains(&n), "consumed {n}");
                        if t == 0 {
                            let x = denrei_rtc_close(inst, a);
                            assert!(allowed.contains(&x), "close {x}");
                        }
                        if r == DENREI_RTC_CLOSED {
                            break;
                        }
                    }
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(5 + round));
        assert_eq!(denrei_rtc_free(inst), DENREI_RTC_OK);
        let ev = c.released();
        stop.store(true, Ordering::SeqCst);
        for t in threads {
            t.join().unwrap();
        }
        // Every attempt admitted before the cutoff got exactly one `closed`.
        let mut begun = begun.lock().unwrap().clone();
        let mut closed: Vec<u64> = ev
            .iter()
            .filter(|e| e.1 == DENREI_RTC_EVENT_CLOSED)
            .map(|e| e.0)
            .collect();
        begun.sort();
        closed.sort();
        assert_eq!(closed, begun, "round {round}");
        c.reclaim();
    }
}

static PUBLISHED: AtomicU64 = AtomicU64::new(0);
static EARLY: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn check_published(context: *mut c_void, event: *const DenreiRtcEvent) {
    // SAFETY: valid for the call.
    let e = unsafe { &*event };
    if e.attempt != 0 && PUBLISHED.load(Ordering::Acquire) < e.attempt {
        EARLY.store(true, Ordering::SeqCst);
    }
    // SAFETY: forwarded as is.
    unsafe { record(context, event) };
}

#[test]
fn no_event_before_begin_returns_the_id() {
    let c = Ctx::new(Recorder::default());
    let json = lo0_json();
    // SAFETY: valid buffer; the context outlives the instance.
    let inst = unsafe { denrei_rtc_new(json.as_ptr(), json.len(), Some(check_published), c.ptr()) };
    for _ in 0..200 {
        // Each attempt closes at once (no usable address), racing the write of its id.
        // SAFETY: the static is writable; `begin` writes it before any event can be delivered.
        let r = unsafe { denrei_rtc_begin(inst, DENREI_RTC_ROLE_DEVICE, 1000, PUBLISHED.as_ptr()) };
        assert_eq!(r, DENREI_RTC_OK);
    }
    assert_eq!(denrei_rtc_free(inst), DENREI_RTC_OK);
    let ev = c.released();
    assert_eq!(
        ev.iter().filter(|e| e.1 == DENREI_RTC_EVENT_CLOSED).count(),
        200
    );
    assert!(!EARLY.load(Ordering::SeqCst));
    c.reclaim();
}
