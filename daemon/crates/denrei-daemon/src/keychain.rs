//! Secrets in the user's login keychain, as generic-password items (docs/spec/06-security.md#keys).
//!
//! A signed build keeps the host's private keys here. An item is created by the daemon (or by
//! `denrei init`, the same signed executable), so its access list trusts that code alone:
//! any other program that asks for it makes the system ask the user first. Items are named by
//! the data directory they belong to, so a `DENREI_HOME` elsewhere never finds this Mac's keys.

/// Named secrets of one data directory.
pub trait Secrets {
    /// The secret, or `None` if there is none.
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
    /// Adds a secret; fails if there is one already.
    fn add(&self, name: &str, data: &[u8]) -> Result<(), String>;
    /// Removes a secret, if there is one.
    fn delete(&self, name: &str) -> Result<(), String>;
    /// Whether there is a secret, without reading it or asking the user anything.
    fn exists(&self, name: &str) -> Result<bool, String>;
}

/// How a failure for want of a login keychain starts.
pub const NO_LOGIN_KEYCHAIN: &str = "there is no login keychain";

/// The service of an item: what Keychain Access shows as its name.
fn service(name: &str) -> String {
    format!("denrei {name}")
}

/// Secrets in memory, for tests.
#[cfg(test)]
#[derive(Default)]
pub struct Memory {
    pub items: std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
    /// Every call fails with this, as a locked keychain would.
    pub fail: Option<String>,
}

#[cfg(test)]
impl Secrets for Memory {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        match &self.fail {
            Some(e) => Err(e.clone()),
            None => Ok(self.items.lock().unwrap().get(name).cloned()),
        }
    }

    fn add(&self, name: &str, data: &[u8]) -> Result<(), String> {
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        let mut items = self.items.lock().unwrap();
        if items.contains_key(name) {
            return Err("already in the keychain".into());
        }
        items.insert(name.to_owned(), data.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), String> {
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        self.items.lock().unwrap().remove(name);
        Ok(())
    }

    fn exists(&self, name: &str) -> Result<bool, String> {
        self.get(name).map(|v| v.is_some())
    }
}

#[cfg(target_os = "macos")]
pub use macos::Keychain;

#[cfg(target_os = "macos")]
mod macos {
    use super::{Secrets, service};
    use core_foundation::array::CFArray;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::data::CFData;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::{CFString, CFStringRef};
    use core_foundation_sys::base::CFTypeRef;
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework_sys::base::SecKeychainRef;
    use security_framework_sys::base::{errSecDuplicateItem, errSecItemNotFound};
    use security_framework_sys::item::{
        kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecClass, kSecClassGenericPassword,
        kSecMatchSearchList, kSecReturnAttributes, kSecReturnData, kSecUseAuthenticationUI,
        kSecUseKeychain, kSecValueData,
    };
    use security_framework_sys::keychain_item::{SecItemAdd, SecItemCopyMatching, SecItemDelete};

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecUseAuthenticationUIFail: CFStringRef;
        fn SecKeychainCopyLogin(keychain: *mut SecKeychainRef) -> i32;
    }

    const INTERACTION_NOT_ALLOWED: i32 = -25308;
    const USER_CANCELED: i32 = -128;
    const AUTH_FAILED: i32 = -25293;
    const NO_SUCH_KEYCHAIN: i32 = -25294;
    const NO_DEFAULT_KEYCHAIN: i32 = -25307;

    /// The login keychain's items of one data directory.
    pub struct Keychain {
        account: String,
        /// The keychain every call is made in: the login keychain, named explicitly so the
        /// default keychain or the search list never decide (tests: one of their own).
        only: SecKeychain,
    }

    fn key(k: CFStringRef) -> CFString {
        // SAFETY: the framework's constant strings.
        unsafe { CFString::wrap_under_get_rule(k) }
    }

    /// What a failed call means, in one line.
    fn explain(rc: i32) -> String {
        let what = match rc {
            INTERACTION_NOT_ALLOWED => {
                "the login keychain is locked, or can't ask for permission now"
            }
            USER_CANCELED | AUTH_FAILED => "access to the keychain item was denied",
            NO_SUCH_KEYCHAIN | NO_DEFAULT_KEYCHAIN => super::NO_LOGIN_KEYCHAIN,
            _ => "",
        };
        let detail = security_framework::base::Error::from_code(rc).to_string();
        if what.is_empty() {
            format!("keychain error: {detail} ({rc})")
        } else {
            format!("{what} ({detail}, {rc})")
        }
    }

    impl Keychain {
        /// The items of the data directory `dir`.
        pub fn for_dir(dir: &std::path::Path) -> Result<Self, String> {
            let canonical = dir
                .canonicalize()
                .map_err(|e| format!("cannot resolve {}: {e}", dir.display()))?;
            let account = canonical
                .to_str()
                .ok_or_else(|| format!("{} is not a UTF-8 path", dir.display()))?
                .to_owned();
            let mut login: SecKeychainRef = std::ptr::null_mut();
            // SAFETY: on success `login` is a keychain reference we own.
            let rc = unsafe { SecKeychainCopyLogin(&mut login) };
            if rc != 0 || login.is_null() {
                return Err(explain(rc));
            }
            Ok(Self {
                account,
                // SAFETY: a copied (+1) reference.
                only: unsafe { SecKeychain::wrap_under_create_rule(login) },
            })
        }

        /// Items in the keychain file `keychain` only (tests).
        #[cfg(test)]
        pub fn in_keychain(account: &str, keychain: SecKeychain) -> Self {
            Self {
                account: account.to_owned(),
                only: keychain,
            }
        }

        fn query(&self, name: &str) -> Vec<(CFString, CFType)> {
            vec![
                (
                    key(unsafe { kSecClass }),
                    key(unsafe { kSecClassGenericPassword }).into_CFType(),
                ),
                (
                    key(unsafe { kSecAttrService }),
                    CFString::new(&service(name)).into_CFType(),
                ),
                (
                    key(unsafe { kSecAttrAccount }),
                    CFString::new(&self.account).into_CFType(),
                ),
            ]
        }

        /// A search, in that keychain only.
        fn search(&self, name: &str) -> Vec<(CFString, CFType)> {
            let mut q = self.query(name);
            let list = CFArray::from_CFTypes(std::slice::from_ref(&self.only));
            q.push((key(unsafe { kSecMatchSearchList }), list.into_CFType()));
            q
        }

        fn copy(&self, q: Vec<(CFString, CFType)>) -> Result<Option<CFType>, String> {
            let q = CFDictionary::from_CFType_pairs(&q);
            let mut out: CFTypeRef = std::ptr::null();
            // SAFETY: a valid query dictionary; on success `out` is an object we own.
            let rc = unsafe { SecItemCopyMatching(q.as_concrete_TypeRef(), &mut out) };
            match rc {
                0 if !out.is_null() => Ok(Some(unsafe { CFType::wrap_under_create_rule(out) })),
                0 => Err("the keychain returned nothing".into()),
                rc if rc == errSecItemNotFound => Ok(None),
                rc => Err(explain(rc)),
            }
        }
    }

    impl Secrets for Keychain {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
            let mut q = self.search(name);
            q.push((
                key(unsafe { kSecReturnData }),
                CFBoolean::true_value().into_CFType(),
            ));
            match self.copy(q)? {
                None => Ok(None),
                Some(v) => v
                    .downcast::<CFData>()
                    .map(|d| Some(d.bytes().to_vec()))
                    .ok_or_else(|| "the keychain item holds no data".into()),
            }
        }

        fn add(&self, name: &str, data: &[u8]) -> Result<(), String> {
            let mut q = self.query(name);
            q.push((
                key(unsafe { kSecAttrLabel }),
                CFString::new(&service(name)).into_CFType(),
            ));
            q.push((
                key(unsafe { kSecValueData }),
                CFData::from_buffer(data).into_CFType(),
            ));
            q.push((key(unsafe { kSecUseKeychain }), self.only.as_CFType()));
            let q = CFDictionary::from_CFType_pairs(&q);
            // SAFETY: a valid attribute dictionary; no result is asked for.
            let rc = unsafe { SecItemAdd(q.as_concrete_TypeRef(), std::ptr::null_mut()) };
            match rc {
                0 => Ok(()),
                rc if rc == errSecDuplicateItem => Err("already in the keychain".into()),
                rc => Err(explain(rc)),
            }
        }

        fn delete(&self, name: &str) -> Result<(), String> {
            let q = CFDictionary::from_CFType_pairs(&self.search(name));
            // SAFETY: a valid query dictionary.
            let rc = unsafe { SecItemDelete(q.as_concrete_TypeRef()) };
            match rc {
                0 => Ok(()),
                rc if rc == errSecItemNotFound => Ok(()),
                rc => Err(explain(rc)),
            }
        }

        fn exists(&self, name: &str) -> Result<bool, String> {
            let mut q = self.search(name);
            q.push((
                key(unsafe { kSecReturnAttributes }),
                CFBoolean::true_value().into_CFType(),
            ));
            q.push((
                key(unsafe { kSecUseAuthenticationUI }),
                key(unsafe { kSecUseAuthenticationUIFail }).into_CFType(),
            ));
            Ok(self.copy(q)?.is_some())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The real keychain calls, on a keychain file of the test's own: never the user's.
        #[test]
        fn items_are_added_read_and_deleted() {
            let dir = tempfile::tempdir().unwrap();
            let mut kc = security_framework::os::macos::keychain::CreateOptions::new()
                .password("test")
                .create(dir.path().join("test.keychain"))
                .unwrap();
            kc.unlock(Some("test")).unwrap();
            let k = Keychain::in_keychain("/Users/u/data", kc);
            assert_eq!(k.get("host_sign").unwrap(), None);
            assert!(!k.exists("host_sign").unwrap());
            k.add("host_sign", b"secret").unwrap();
            assert!(k.add("host_sign", b"other").is_err());
            assert!(k.exists("host_sign").unwrap());
            assert_eq!(k.get("host_sign").unwrap().as_deref(), Some(&b"secret"[..]));
            assert_eq!(k.get("host_box").unwrap(), None);
            // Another data directory's items are others.
            let other = Keychain::in_keychain("/Users/u/other", k.only.clone());
            assert_eq!(other.get("host_sign").unwrap(), None);
            k.delete("host_sign").unwrap();
            k.delete("host_sign").unwrap();
            assert_eq!(k.get("host_sign").unwrap(), None);
        }
    }
}
