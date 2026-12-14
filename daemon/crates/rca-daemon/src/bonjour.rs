//! Bonjour registrations of the local path's service (docs/spec/04-transport.md#discovery).
//!
//! Each tag is one registration with the system's mDNS responder, held for as long as the
//! tag is announced. A tag that is already taken on the network is not renamed (a renamed
//! tag is no tag): the registration fails instead, and [`Registration::run`] reports it.

/// One registered service instance; unregistered when dropped.
pub struct Registration(imp::Handle);

impl Registration {
    /// Registers `name` as an instance of `service_type` on `port`, with the TXT record
    /// `v=1`.
    pub fn new(name: &str, service_type: &str, port: u16) -> anyhow::Result<Self> {
        imp::register(name, service_type, port).map(Self)
    }

    /// Follows the registration. Returns only when it failed or was withdrawn, for example
    /// when another service took the name.
    pub async fn run(&mut self) -> anyhow::Error {
        self.0.run().await
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::Cell;
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::fd::{AsRawFd, RawFd};
    use std::ptr;

    use tokio::io::Interest;
    use tokio::io::unix::AsyncFd;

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
        // SAFETY: `context` is the handle's `Reply`, allocated with `Box::into_raw` and
        // freed only after the reference is deallocated; replies are delivered only from
        // `DNSServiceProcessResult`, on the task that owns the handle.
        let reply = unsafe { &*context.cast::<Reply>() };
        if reply.get().is_none() {
            reply.set(Some(code));
        }
    }

    struct Fd(RawFd);

    impl AsRawFd for Fd {
        fn as_raw_fd(&self) -> RawFd {
            self.0
        }
    }

    pub struct Handle {
        sd: DnsServiceRef,
        /// Watches the responder's socket, which `sd` owns. Dropped before `sd`.
        fd: Option<AsyncFd<Fd>>,
        /// From `Box::into_raw`; the responder holds it as the callback context.
        reply: *mut Reply,
    }

    // `sd` and `reply` are only used through `&mut self` or on drop, so by one thread at a
    // time.
    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            self.fd = None;
            // SAFETY: a reference DNSServiceRegister returned, deallocated once; it closes
            // the socket, which is no longer watched. No reply arrives after this, so the
            // context can be freed, once.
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
        // the reference is deallocated (see Drop). Registered in the local domain only.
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
        let mut handle = Handle {
            sd,
            fd: None,
            reply,
        };
        // SAFETY: a live reference.
        let fd = unsafe { DNSServiceRefSockFD(sd) };
        anyhow::ensure!(fd >= 0, "no socket for the Bonjour registration");
        // SAFETY: the socket stays open, and the same, until `sd` is deallocated, and the
        // watch is dropped before that.
        let watch = unsafe { AsyncFd::register_with_interest(Fd(fd), Interest::READABLE) };
        handle.fd =
            Some(watch.map_err(|_| anyhow::anyhow!("cannot watch the Bonjour registration"))?);
        Ok(handle)
    }

    /// Whether `fd` has data now, without waiting.
    fn has_data(fd: RawFd) -> std::io::Result<bool> {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: one valid pollfd, no wait.
            let n = unsafe { libc::poll(&mut p, 1, 0) };
            if n >= 0 {
                return Ok(n > 0 && p.revents & (libc::POLLIN | libc::POLLHUP) != 0);
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }

    impl Handle {
        pub async fn run(&mut self) -> anyhow::Error {
            loop {
                let fd = self.fd.as_ref().expect("watched while alive");
                let mut ready = match fd.readable().await {
                    Ok(r) => r,
                    Err(e) => return e.into(),
                };
                // Every reply waiting now, then wait for more. Checked before each call:
                // `DNSServiceProcessResult` blocks when there is nothing to read, and
                // readiness can be stale. The responder writes each reply whole.
                loop {
                    match has_data(fd.get_ref().0) {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => return e.into(),
                    }
                    // SAFETY: a live reference whose socket has data.
                    let err = unsafe { DNSServiceProcessResult(self.sd) };
                    if err != 0 {
                        return anyhow::anyhow!("the mDNS responder failed ({err})");
                    }
                    // SAFETY: the live context; no reply is being delivered now.
                    match unsafe { (*self.reply).get() } {
                        None => {}
                        Some(WITHDRAWN) => {
                            return anyhow::anyhow!("the registration was withdrawn");
                        }
                        Some(code) => {
                            return anyhow::anyhow!("Bonjour registration failed ({code})");
                        }
                    }
                }
                ready.clear_ready();
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub struct Handle;

    pub fn register(_: &str, _: &str, _: u16) -> anyhow::Result<Handle> {
        anyhow::bail!("Bonjour is only supported on macOS")
    }

    impl Handle {
        pub async fn run(&mut self) -> anyhow::Error {
            std::future::pending().await
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A taken name is reported, not renamed.
    #[tokio::test]
    async fn a_taken_tag_fails() {
        let name = format!("rca-test-{}", std::process::id());
        let mut first = Registration::new(&name, "_rca-test._tcp", 9).unwrap();
        // Registered (probing done) before the second one asks for the name.
        let first_alive = tokio::time::timeout(Duration::from_secs(3), first.run())
            .await
            .is_err();
        let mut second = Registration::new(&name, "_rca-test._tcp", 10).unwrap();
        let second_failed = tokio::time::timeout(Duration::from_secs(10), second.run())
            .await
            .is_ok();
        assert!(first_alive);
        assert!(second_failed);
    }
}
