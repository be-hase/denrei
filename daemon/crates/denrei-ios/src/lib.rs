//! The Rust code of the iPhone's app, as one static library: two would each bring a copy of the
//! standard library, and an app can't link both.
//!
//! It has the C ABI of `denrei-rtc` as it is (`denrei_rtc.h`), that of `denrei-device` in
//! [`device`], and here that of `denrei-app`
//! (`include/denrei_app.h`): the sessions of a paired Mac behind an id, and one function that takes
//! JSON and gives JSON ([`denrei_app::Host::call`]).
//!
//! Hosts are `uint64_t` ids, never pointers, and never used again within the process. A call looks
//! its id up and holds the host's own lock while it runs, so calls may come from any thread and
//! those about one host go one after the other. `denrei_app_close` takes the id away: a call that
//! runs then ends first, as it has the host too. What the caller hands over is read during the call
//! and not kept. An answer is the caller's until it gives it back with `denrei_app_free`. Panics
//! are caught at every entry, and never unwind into the caller.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use denrei_app::Host;
// Linked for its C ABI, which nothing here calls.
extern crate denrei_rtc;

pub mod device;

pub const DENREI_APP_OK: i32 = 0;
pub const DENREI_APP_CLOSED: i32 = -1;
pub const DENREI_APP_INVALID: i32 = -2;
pub const DENREI_APP_PANICKED: i32 = -3;

/// An answer: `len` bytes of JSON, made here and given back with [`denrei_app_free`].
#[repr(C)]
pub struct DenreiAppAnswer {
    pub bytes: *mut u8,
    pub len: usize,
}

impl DenreiAppAnswer {
    const NONE: Self = Self {
        bytes: std::ptr::null_mut(),
        len: 0,
    };

    fn of(bytes: Vec<u8>) -> Self {
        let bytes = bytes.into_boxed_slice();
        let len = bytes.len();
        Self {
            bytes: Box::into_raw(bytes).cast(),
            len,
        }
    }
}

type Hosts = HashMap<u64, Arc<Mutex<Host>>>;

static HOSTS: LazyLock<Mutex<Hosts>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn hosts() -> MutexGuard<'static, Hosts> {
    HOSTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The sessions of one Mac, with nothing in them yet, until `denrei_app_close`.
#[unsafe(no_mangle)]
pub extern "C" fn denrei_app_open() -> u64 {
    catch_unwind(|| {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        hosts().insert(id, Arc::default());
        id
    })
    .unwrap_or(0)
}

/// They go, once no call uses them any more. Nothing for an id that isn't there.
#[unsafe(no_mangle)]
pub extern "C" fn denrei_app_close(host: u64) {
    let _ = catch_unwind(|| {
        // Dropped after the table's lock.
        let gone = hosts().remove(&host);
        drop(gone);
    });
}

/// Something the Mac said or the user did (`Host::call`), and what changed with it.
///
/// # Safety
/// `call` must be valid for `len` bytes, and `answer` for a write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_app_tell(
    host: u64,
    call: *const u8,
    len: usize,
    answer: *mut DenreiAppAnswer,
) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe {
        answered(call, len, answer, |call| {
            let host = hosts().get(&host).cloned().ok_or(DENREI_APP_CLOSED)?;
            let call = std::str::from_utf8(call).map_err(|_| DENREI_APP_INVALID)?;
            // One that panicked may have been left between two states: it goes on, as what the Mac
            // says next puts most of it right.
            let mut host = host.lock().unwrap_or_else(PoisonError::into_inner);
            host.call(call).map_err(|_| DENREI_APP_INVALID)
        })
    }
}

/// `denrei_app::ask`: a question about no Mac.
///
/// # Safety
/// `question` must be valid for `len` bytes, and `answer` for a write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_app_ask(
    question: *const u8,
    len: usize,
    answer: *mut DenreiAppAnswer,
) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe {
        answered(question, len, answer, |question| {
            denrei_app::ask(question).map_err(|_| DENREI_APP_INVALID)
        })
    }
}

/// Takes an answer back. One that is empty is nothing to take.
///
/// # Safety
/// `answer` must be as a call here gave it, and is given back once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_app_free(answer: DenreiAppAnswer) {
    if !answer.bytes.is_null() {
        let bytes = std::ptr::slice_from_raw_parts_mut(answer.bytes, answer.len);
        // SAFETY: `DenreiAppAnswer::of` made it of a box of this length.
        drop(unsafe { Box::from_raw(bytes) });
    }
}

/// Runs `f` on what the caller handed over, and gives the caller its answer: an empty one unless the
/// result is `DENREI_APP_OK`.
///
/// # Safety
/// `asked` must be valid for `len` bytes, or null, and `answer` for a write, or null.
unsafe fn answered(
    asked: *const u8,
    len: usize,
    answer: *mut DenreiAppAnswer,
    f: impl FnOnce(&[u8]) -> Result<Vec<u8>, i32>,
) -> i32 {
    if answer.is_null() {
        return DENREI_APP_INVALID;
    }
    let said = catch_unwind(AssertUnwindSafe(|| {
        if asked.is_null() {
            return Err(DENREI_APP_INVALID);
        }
        // SAFETY: the caller guarantees it for the time of the call, and nothing keeps it.
        f(unsafe { std::slice::from_raw_parts(asked, len) }).map(DenreiAppAnswer::of)
    }));
    let (code, said) = match said {
        Ok(Ok(said)) => (DENREI_APP_OK, said),
        Ok(Err(code)) => (code, DenreiAppAnswer::NONE),
        Err(_) => (DENREI_APP_PANICKED, DenreiAppAnswer::NONE),
    };
    // SAFETY: not null, and the caller guarantees that it can be written.
    unsafe { answer.write(said) };
    code
}

#[cfg(test)]
mod tests;
