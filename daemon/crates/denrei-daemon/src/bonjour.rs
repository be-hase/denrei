//! Bonjour registrations of the local path's service (docs/spec/04-transport.md#discovery).
//!
//! Each tag is one registration with the system's mDNS responder, held for as long as the
//! tag is announced. A tag that is already taken on the network is not renamed (a renamed
//! tag is no tag): the registration fails instead, and [`Registration::run`] reports it.
//!
//! The responder's API blocks while it registers and while it reads a reply, so each
//! registration is made and followed on its own thread, never on the async runtime. A
//! responder that stalls holds only that thread; the registration ends with the process.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::oneshot;

/// One registered service instance; withdrawn when dropped.
pub struct Registration {
    stop: Arc<AtomicBool>,
    failed: oneshot::Receiver<anyhow::Error>,
}

impl Registration {
    /// Registers `name` as an instance of `service_type` on `port`, with the TXT record
    /// `v=1`, in the local domain. `held` is dropped once the registration is withdrawn.
    pub fn new(
        name: &str,
        service_type: &str,
        port: u16,
        held: impl Send + 'static,
    ) -> anyhow::Result<Self> {
        let (name, service_type) = (name.to_owned(), service_type.to_owned());
        let stop = Arc::new(AtomicBool::new(false));
        let (failed_tx, failed) = oneshot::channel();
        let stopping = stop.clone();
        std::thread::Builder::new()
            .name("denrei-bonjour".into())
            .spawn(move || {
                let held = held;
                // Registering waits for the responder too, so it happens here as well.
                match imp::register(&name, &service_type, port) {
                    Ok(handle) => {
                        if let Err(e) = handle.follow(&stopping) {
                            let _ = failed_tx.send(e);
                        }
                        // Withdrawn before `held` goes.
                        drop(handle);
                    }
                    Err(e) => {
                        let _ = failed_tx.send(e);
                    }
                }
                drop(held);
            })?;
        Ok(Self { stop, failed })
    }

    /// Resolves only when the registration failed or was withdrawn, for example when another
    /// service took the name.
    pub async fn run(&mut self) -> anyhow::Error {
        match (&mut self.failed).await {
            Ok(e) => e,
            Err(_) => anyhow::anyhow!("the registration ended"),
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::Cell;
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[repr(C)]
    struct DnsServiceOpaque {
        _private: [u8; 0],
    }
    type DnsServiceRef = *mut DnsServiceOpaque;
    type RegisterReply = unsafe extern "C" fn(
        sd_ref: DnsServiceRef,
        flags: u32,
        error: i32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        context: *mut c_void,
    );

    // dns_sd.h, part of libSystem.
    unsafe extern "C" {
        fn DNSServiceRegister(
            sd_ref: *mut DnsServiceRef,
            flags: u32,
            interface_index: u32,
            name: *const c_char,
            regtype: *const c_char,
            domain: *const c_char,
            host: *const c_char,
            port: u16,
            txt_len: u16,
            txt_record: *const c_void,
            callback: Option<RegisterReply>,
            context: *mut c_void,
        ) -> i32;
        fn DNSServiceRefSockFD(sd_ref: DnsServiceRef) -> c_int;
        fn DNSServiceProcessResult(sd_ref: DnsServiceRef) -> i32;
        fn DNSServiceRefDeallocate(sd_ref: DnsServiceRef);
    }

    const FLAG_ADD: u32 = 0x2;
    const FLAG_NO_AUTO_RENAME: u32 = 0x8;
    const TXT: &[u8] = b"\x03v=1";
    /// Not an mDNS error code: the registration was withdrawn without one.
    const WITHDRAWN: i32 = 1;
    /// How often the thread looks at its stop flag while nothing arrives.
    const POLL_MS: c_int = 200;

    /// The first failure reported, if any. Several replies can arrive in one
    /// `DNSServiceProcessResult`: a later success must not hide an earlier failure.
    type Reply = Cell<Option<i32>>;

    unsafe extern "C" fn on_reply(
        _sd: DnsServiceRef,
        flags: u32,
        error: i32,
        _name: *const c_char,
        _regtype: *const c_char,
        _domain: *const c_char,
        context: *mut c_void,
    ) {
        let code = if error != 0 {
            error
        } else if flags & FLAG_ADD == 0 {
            WITHDRAWN
        } else {
            return;
        };
        // SAFETY: `context` is the handle's `Reply`, from `Box::into_raw`, freed only after
        // the reference is deallocated; replies are delivered only from
        // `DNSServiceProcessResult`, on the thread that owns the handle.
        let reply = unsafe { &*context.cast::<Reply>() };
        if reply.get().is_none() {
            reply.set(Some(code));
        }
    }

    pub struct Handle {
        sd: DnsServiceRef,
        /// From `Box::into_raw`; the responder holds it as the callback context.
        reply: *mut Reply,
    }

    // Moved once to the thread that follows it, and used there only.
    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a reference DNSServiceRegister returned, deallocated once. No reply
            // arrives after this, so the context can be freed, once.
            unsafe {
                DNSServiceRefDeallocate(self.sd);
                drop(Box::from_raw(self.reply));
            }
        }
    }

    pub fn register(name: &str, service_type: &str, port: u16) -> anyhow::Result<Handle> {
        let name = CString::new(name)?;
        let regtype = CString::new(service_type)?;
        let reply: *mut Reply = Box::into_raw(Box::new(Cell::new(None)));
        let mut sd: DnsServiceRef = ptr::null_mut();
        // SAFETY: valid C strings and TXT buffer for the call; the context stays valid until
        // the reference is deallocated (see Drop).
        let err = unsafe {
            DNSServiceRegister(
                &mut sd,
                FLAG_NO_AUTO_RENAME,
                0,
                name.as_ptr(),
                regtype.as_ptr(),
                c"local.".as_ptr(),
                ptr::null(),
                port.to_be(),
                TXT.len() as u16,
                TXT.as_ptr().cast(),
                Some(on_reply),
                reply.cast(),
            )
        };
        if err != 0 || sd.is_null() {
            // SAFETY: no reference holds the context.
            drop(unsafe { Box::from_raw(reply) });
            anyhow::bail!("Bonjour registration failed ({err})");
        }
        Ok(Handle { sd, reply })
    }

    impl Handle {
        /// Processes replies until a failure, or until `stop` is set. Blocks the thread.
        pub fn follow(&self, stop: &AtomicBool) -> anyhow::Result<()> {
            // SAFETY: a live reference.
            let fd = unsafe { DNSServiceRefSockFD(self.sd) };
            anyhow::ensure!(fd >= 0, "no socket for the Bonjour registration");
            while !stop.load(Ordering::Relaxed) {
                let mut p = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid pollfd.
                let n = unsafe { libc::poll(&mut p, 1, POLL_MS) };
                if n < 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(e.into());
                }
                if n == 0 {
                    continue;
                }
                // SAFETY: a live reference, on its own thread, where blocking is fine.
                let err = unsafe { DNSServiceProcessResult(self.sd) };
                anyhow::ensure!(err == 0, "the mDNS responder failed ({err})");
                // SAFETY: the live context; no reply is being delivered now.
                match unsafe { (*self.reply).get() } {
                    None => {}
                    Some(WITHDRAWN) => anyhow::bail!("the registration was withdrawn"),
                    Some(code) => anyhow::bail!("Bonjour registration failed ({code})"),
                }
            }
            Ok(())
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::atomic::AtomicBool;

    pub struct Handle;

    pub fn register(_: &str, _: &str, _: u16) -> anyhow::Result<Handle> {
        anyhow::bail!("Bonjour is only supported on macOS")
    }

    impl Handle {
        pub fn follow(&self, _: &AtomicBool) -> anyhow::Result<()> {
            Ok(())
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A taken name is reported, not renamed.
    #[tokio::test]
    #[ignore = "relies on the system mDNS responder probing within fixed times, which fails under load; run with --ignored"]
    async fn a_taken_tag_fails() {
        let name = format!("denrei-test-{}", std::process::id());
        let mut first = Registration::new(&name, "_denrei-test._tcp", 9, ()).unwrap();
        // Registered (probing done) before the second one asks for the name.
        let first_alive = tokio::time::timeout(Duration::from_secs(3), first.run())
            .await
            .is_err();
        let mut second = Registration::new(&name, "_denrei-test._tcp", 10, ()).unwrap();
        let second_failed = tokio::time::timeout(Duration::from_secs(10), second.run())
            .await
            .is_ok();
        assert!(first_alive);
        assert!(second_failed);
    }
}
