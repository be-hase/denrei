//! The C ABI of `denrei-device` (`include/denrei_device.h`): the device behind an id, one function
//! that takes a JSON command and gives a JSON answer ([`Device::call`]), and the app's functions
//! that the device calls ([`DenreiDevicePlatform`]).
//!
//! The app's `context` is held by whatever may still use it: tasks of a device that was closed,
//! and a request under way. When the last of them is gone, `release` gives it back.

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::catch_unwind;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use denrei_device::{Device, HttpAnswer, PairedHost, Platform, Sign};
use p256::ecdsa::Signature;

use crate::{DenreiAppAnswer, answered};

pub const DENREI_DEVICE_OK: i32 = 0;
pub const DENREI_DEVICE_CLOSED: i32 = -1;
pub const DENREI_DEVICE_INVALID: i32 = -2;
pub const DENREI_DEVICE_PANICKED: i32 = -3;

/// Where the app's `post` puts its answer.
pub struct DenreiDeviceReply(Mutex<Option<Vec<u8>>>);

type Bytes = *const u8;
type Event = unsafe extern "C" fn(*mut c_void, u64, Bytes, usize, Bytes, usize, Bytes, usize);
type Store = unsafe extern "C" fn(*mut c_void, Bytes, usize) -> bool;
type SignWith = unsafe extern "C" fn(*mut c_void, Bytes, usize, *mut u8) -> bool;
type Post = unsafe extern "C" fn(*mut c_void, Bytes, usize, Bytes, usize, *mut DenreiDeviceReply);
type Log = unsafe extern "C" fn(*mut c_void, Bytes, usize);
type Release = unsafe extern "C" fn(*mut c_void);

/// The app around the device: a function may be null as C gives it, and then nothing is opened.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DenreiDevicePlatform {
    pub context: *mut c_void,
    pub event: Option<Event>,
    pub store: Option<Store>,
    pub sign: Option<SignWith>,
    pub post: Option<Post>,
    pub log: Option<Log>,
    pub release: Option<Release>,
}

struct App {
    context: *mut c_void,
    event: Event,
    store: Store,
    sign: SignWith,
    post: Post,
    log: Log,
    release: Release,
}

// SAFETY: the app's functions may be called from any thread, with `context` (the header says so).
unsafe impl Send for App {}
// SAFETY: as above, also from several at once.
unsafe impl Sync for App {}

impl App {
    fn new(p: &DenreiDevicePlatform) -> Option<Self> {
        Some(Self {
            context: p.context,
            event: p.event?,
            store: p.store?,
            sign: p.sign?,
            post: p.post?,
            log: p.log?,
            release: p.release?,
        })
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // SAFETY: nothing has the app any more, so nothing uses `context` after this.
        unsafe { (self.release)(self.context) }
    }
}

impl Platform for App {
    fn post(&self, url: &str, body: &[u8]) -> Result<HttpAnswer, String> {
        let reply = DenreiDeviceReply(Mutex::default());
        // SAFETY: `context` isn't released yet, and the rest is valid during the call.
        unsafe {
            let (url, url_len) = (url.as_ptr(), url.len());
            (self.post)(
                self.context,
                url,
                url_len,
                body.as_ptr(),
                body.len(),
                (&raw const reply).cast_mut(),
            );
        }
        let answer = reply.0.into_inner().unwrap_or_else(PoisonError::into_inner);
        HttpAnswer::read(&answer.ok_or("the app gave no answer")?)
    }

    fn store(&self, host: &PairedHost) -> bool {
        serde_json::to_vec(host).is_ok_and(|json| {
            // SAFETY: as in `post`.
            unsafe { (self.store)(self.context, json.as_ptr(), json.len()) }
        })
    }

    fn event(&self, link: u64, host: &str, kind: &str, json: &str) {
        // SAFETY: as in `post`.
        unsafe {
            (self.event)(
                self.context,
                link,
                host.as_ptr(),
                host.len(),
                kind.as_ptr(),
                kind.len(),
                json.as_ptr(),
                json.len(),
            );
        }
    }

    fn log(&self, line: &str) {
        // SAFETY: as in `post`.
        unsafe { (self.log)(self.context, line.as_ptr(), line.len()) }
    }
}

impl Sign for App {
    fn sign(&self, message: &[u8]) -> Option<Signature> {
        let mut signature = [0u8; 64];
        // SAFETY: as in `post`, and the signature has the room the header says.
        let signed = unsafe {
            let (at, len) = (message.as_ptr(), message.len());
            (self.sign)(self.context, at, len, signature.as_mut_ptr())
        };
        signed.then(|| Signature::from_slice(&signature).ok())?
    }
}

type Devices = HashMap<u64, Arc<Device>>;

static DEVICES: LazyLock<Mutex<Devices>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn devices() -> MutexGuard<'static, Devices> {
    DEVICES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A device as `setup` describes it, until `denrei_device_close`.
///
/// # Safety
/// `platform` must be null or valid for a read, its functions be as the header says, and `setup`
/// be null or valid for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_device_open(
    platform: *const DenreiDevicePlatform,
    setup: *const u8,
    len: usize,
) -> u64 {
    catch_unwind(|| {
        // SAFETY: forwarded from the caller.
        let app = unsafe { platform.as_ref() }.and_then(App::new);
        let Some(app) = app.map(Arc::new) else {
            return 0;
        };
        if setup.is_null() {
            return 0;
        }
        // SAFETY: the caller guarantees it for the time of the call, and nothing keeps it.
        let setup = unsafe { std::slice::from_raw_parts(setup, len) };
        match Device::open(setup, app.clone()) {
            Ok(device) => {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                devices().insert(id, Arc::new(device));
                id
            }
            Err(why) => {
                app.log(&format!("no device: {why}"));
                0
            }
        }
    })
    .unwrap_or(0)
}

/// Runs a command (`Device::call`).
///
/// # Safety
/// `command` must be valid for `len` bytes, and `answer` for a write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_device_call(
    device: u64,
    command: *const u8,
    len: usize,
    answer: *mut DenreiAppAnswer,
) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe {
        answered(command, len, answer, |command| {
            // The table isn't locked during the call: the device calls the app back.
            let device = devices()
                .get(&device)
                .cloned()
                .ok_or(DENREI_DEVICE_CLOSED)?;
            let said = device.call(command).map_err(|_| DENREI_DEVICE_INVALID)?;
            Ok(said.to_string().into_bytes())
        })
    }
}

/// The app's answer to a `post`.
///
/// # Safety
/// `reply` must be the one `post` was called with, before it returns, and `answer` valid for `len`
/// bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn denrei_device_answer(
    reply: *mut DenreiDeviceReply,
    answer: *const u8,
    len: usize,
) {
    if answer.is_null() {
        return;
    }
    // SAFETY: the caller guarantees both, and a shared reference is all that is ever made of it.
    if let Some(reply) = unsafe { reply.as_ref() } {
        // SAFETY: as above.
        let answer = unsafe { std::slice::from_raw_parts(answer, len) }.to_vec();
        *reply.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
    }
}

/// The device goes, once no call uses it any more. Nothing for an id that isn't there.
#[unsafe(no_mangle)]
pub extern "C" fn denrei_device_close(device: u64) {
    let _ = catch_unwind(|| {
        // Dropped after the table's lock.
        let gone = devices().remove(&device);
        drop(gone);
    });
}

#[cfg(test)]
mod tests;
