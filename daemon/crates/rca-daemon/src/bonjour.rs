//! Bonjour registrations of the local path's service (docs/spec/04-transport.md#discovery).
//!
//! Each tag is one registration with the system's mDNS responder, held for as long as the
//! tag is announced. Nothing is read back (no callback, which also rules out failing on a
//! name conflict): a registration that fails or gets renamed only means devices don't find
//! the host by that tag, and discovery is only a hint.

/// One registered service instance; unregistered when dropped.
pub struct Registration(#[allow(dead_code)] imp::Handle);

impl Registration {
    /// Registers `name` as an instance of `service_type` on `port`, with the TXT record
    /// `v=1`.
    pub fn new(name: &str, service_type: &str, port: u16) -> anyhow::Result<Self> {
        imp::register(name, service_type, port).map(Self)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CString, c_char, c_void};
    use std::ptr;

    #[repr(C)]
    struct DnsServiceOpaque {
        _private: [u8; 0],
    }
    type DnsServiceRef = *mut DnsServiceOpaque;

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
            callback: Option<unsafe extern "C" fn()>,
            context: *mut c_void,
        ) -> i32;
        fn DNSServiceRefDeallocate(sd_ref: DnsServiceRef);
    }

    const TXT: &[u8] = b"\x03v=1";

    pub struct Handle(DnsServiceRef);

    // The reference is only deallocated, never used from two threads at once.
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a reference DNSServiceRegister returned, deallocated once.
            unsafe { DNSServiceRefDeallocate(self.0) }
        }
    }

    pub fn register(name: &str, service_type: &str, port: u16) -> anyhow::Result<Handle> {
        let name = CString::new(name)?;
        let regtype = CString::new(service_type)?;
        let mut sd: DnsServiceRef = ptr::null_mut();
        // SAFETY: valid C strings and TXT buffer for the call; no callback, so the
        // responder's answers are never read and no context is needed.
        let err = unsafe {
            DNSServiceRegister(
                &mut sd,
                0,
                0,
                name.as_ptr(),
                regtype.as_ptr(),
                ptr::null(),
                ptr::null(),
                port.to_be(),
                TXT.len() as u16,
                TXT.as_ptr().cast(),
                None,
                ptr::null_mut(),
            )
        };
        anyhow::ensure!(
            err == 0 && !sd.is_null(),
            "Bonjour registration failed ({err})"
        );
        Ok(Handle(sd))
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub struct Handle;

    pub fn register(_: &str, _: &str, _: u16) -> anyhow::Result<Handle> {
        anyhow::bail!("Bonjour is only supported on macOS")
    }
}
