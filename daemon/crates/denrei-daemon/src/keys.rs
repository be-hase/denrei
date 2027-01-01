//! The host's long-term keys (docs/spec/06-security.md#keys): a signing key that is the
//! host's identity and a box key that devices seal messages to. Both are P-256, as PKCS#8 PEM.
//!
//! Where they are kept depends on the build. A build signed with a team identifier (denrei for
//! Mac) keeps them in the login keychain, readable without a prompt only by its own code
//! (`keychain`); PEM files an earlier build left are moved there on first start. Other builds
//! (cargo) keep them as files in the data directory, readable only by the user.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use denrei_proto::ids::{Id, encode_id, id_of, pub_bytes};
use denrei_proto::rng::OsRng;
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::Generate;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};

use crate::keychain::Secrets;

/// The keys, private parts included. Nothing prints or exports them: no `Debug`, and no
/// command shows more than the public keys and the host id.
pub struct HostKeys {
    pub sign: SigningKey,
    pub boxk: SecretKey,
    pub id: Id,
}

const SIGN: &str = "host_sign";
const BOX: &str = "host_box";

fn files(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("host_sign.pem"), dir.join("host_box.pem"))
}

/// Writes a file whole or not at all: a temporary file, then a rename.
fn write_atomic(path: &Path, pem: &str) -> anyhow::Result<()> {
    let tmp = path.with_extension(format!("pem.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("cannot create {}", tmp.display()))?;
    f.write_all(pem.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot create {}", path.display()))?;
    sync_dir(path);
    Ok(())
}

fn sync_dir(path: &Path) {
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
}

/// Whether there may be anything at `path`: a broken link counts, and so does an entry that
/// can't be looked at.
fn present(path: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Keys that already exist, as `create` reports them (`denrei init` tells this apart from a
/// failure to make keys).
#[derive(Debug)]
pub struct KeysExist(pub String);

impl std::fmt::Display for KeysExist {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KeysExist {}

fn exist_error(message: String) -> anyhow::Error {
    anyhow::Error::new(KeysExist(message))
}

/// Overwrites a key file with zeros, then removes it. Only a regular file with no other
/// names is overwritten; a link (symbolic or hard) is only removed, so a key elsewhere is
/// never touched.
fn wipe(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let opened = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    // A link fails to open (ELOOP), and is only removed. What was opened is checked itself.
    // Any other failure stops here, so a key is never removed without being overwritten.
    match opened {
        Ok(mut f) => {
            let meta = f
                .metadata()
                .with_context(|| format!("cannot read {}", path.display()))?;
            if meta.is_file() && meta.nlink() == 1 {
                f.write_all(&vec![0; usize::try_from(meta.len()).unwrap_or(0)])?;
                f.sync_all()?;
            }
        }
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {}
        Err(e) => bail!(
            "cannot overwrite {} before removing it: {e}; make it writable (chmod u+w) or remove it",
            path.display()
        ),
    }
    std::fs::remove_file(path).with_context(|| format!("cannot remove {}", path.display()))?;
    sync_dir(path);
    Ok(())
}

/// Whether a key file holds `key` as written (`pem`), or is that file partly or wholly
/// overwritten with zeros by a `wipe` that didn't finish.
/// Only a regular file is read, without following a link or waiting on a FIFO.
fn holds(path: &Path, key: &SecretKey) -> bool {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !f.metadata()?.is_file() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let mut found = Vec::new();
        f.read_to_end(&mut found)?;
        Ok(found)
    };
    let (Ok(found), Ok(written)) = (read(), pem(key)) else {
        return false;
    };
    let written = written.as_bytes();
    if parse(&found, "").is_ok_and(|k| k.to_bytes() == key.to_bytes()) {
        return true;
    }
    let zeros = found.iter().take_while(|&&b| b == 0).count();
    found.len() == written.len() && found[zeros..] == written[zeros..]
}

fn parse(pem: &[u8], what: &str) -> anyhow::Result<SecretKey> {
    std::str::from_utf8(pem)
        .ok()
        .and_then(|pem| SecretKey::from_pkcs8_pem(pem).ok())
        .ok_or_else(|| anyhow::anyhow!("{what} is not a P-256 private key"))
}

fn read_key(path: &Path) -> anyhow::Result<SecretKey> {
    let pem = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse(&pem, &path.display().to_string())
}

fn pem(key: &SecretKey) -> anyhow::Result<String> {
    Ok(key.to_pkcs8_pem(LineEnding::LF)?.to_string())
}

/// One key or initialization at a time in a data directory: two would mix their keys.
fn lock(dir: &Path) -> anyhow::Result<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(".init.lock"))
        .with_context(|| format!("cannot create a lock in {}", dir.display()))?;
    lock.lock().context("cannot lock the key directory")?;
    Ok(lock)
}

/// A keychain failure, said so that it is not taken for missing keys.
fn keychain_error(what: &str, e: String) -> anyhow::Error {
    anyhow::anyhow!(
        "cannot {what} the host keys in the login keychain: {e}. Unlock the keychain (or allow \
         Denrei access) and start Denrei again; new keys are not made while the keychain can't \
         be read, as they would unpair every device"
    )
}

/// The keychain items of `dir` for this build, if it is one that keeps its keys there.
fn this_builds_keychain(dir: &Path) -> anyhow::Result<Option<Box<dyn Secrets>>> {
    match crate::codesign::own() {
        crate::codesign::Signature::Unsigned => Ok(None),
        crate::codesign::Signature::Unknown(why) => {
            bail!(
                "cannot tell where this build keeps the host keys: its signature can't be read ({why})"
            )
        }
        #[cfg(target_os = "macos")]
        crate::codesign::Signature::Team { .. } => {
            let kc = crate::keychain::Keychain::for_dir(dir).map_err(anyhow::Error::msg)?;
            Ok(Some(Box::new(kc)))
        }
        #[cfg(not(target_os = "macos"))]
        crate::codesign::Signature::Team { .. } => Ok(None),
    }
}

/// Refuses when a signed build keeps keys (or one key, from a run cut short) for `dir` in the
/// keychain: they are this Mac's identity, and new files beside them would be a second one.
/// Only looks: nothing is read and nothing is asked. A search that fails refuses too.
fn not_in_keychain(dir: &Path, kc: &dyn Secrets) -> anyhow::Result<()> {
    let found = kc.exists(SIGN).and_then(|s| Ok(s || kc.exists(BOX)?));
    match found {
        Ok(false) => Ok(()),
        Ok(true) => bail!(
            "the host keys of {} are in the login keychain, kept by Denrei for Mac; this build \
             is not signed and can't use them",
            dir.display()
        ),
        Err(e) => bail!(
            "cannot check the login keychain for host keys of {} kept by Denrei for Mac: {e}",
            dir.display()
        ),
    }
}

impl HostKeys {
    fn from_keys(sign: SecretKey, boxk: SecretKey) -> Self {
        let sign = SigningKey::from(sign);
        let id = id_of(sign.verifying_key());
        Self { sign, boxk, id }
    }

    /// The keys of the data directory `dir`, or `None` before `denrei init`.
    pub fn load(dir: &Path) -> anyhow::Result<Option<Self>> {
        match this_builds_keychain(dir)? {
            Some(kc) => Self::load_from_keychain(dir, kc.as_ref()),
            None => Self::load_files(dir),
        }
    }

    /// Creates new keys. Refuses to replace existing ones: that would orphan every device.
    pub fn create(dir: &Path) -> anyhow::Result<Self> {
        match this_builds_keychain(dir)? {
            Some(kc) => Self::create_in_keychain(dir, kc.as_ref()),
            // Tests make keys in many directories: they don't look in the user's keychain.
            #[cfg(all(target_os = "macos", not(test)))]
            None => Self::create_files_unless(dir, || {
                match crate::keychain::Keychain::for_dir(dir) {
                    Ok(kc) => not_in_keychain(dir, &kc),
                    // Without a login keychain no signed build can keep keys there.
                    Err(e) if e.starts_with(crate::keychain::NO_LOGIN_KEYCHAIN) => Ok(()),
                    Err(e) => bail!(
                        "cannot check the login keychain for host keys kept by Denrei for Mac: {e}"
                    ),
                }
            }),
            #[cfg(any(not(target_os = "macos"), test))]
            None => Self::create_files(dir),
        }
    }

    /// Where the keys of `dir` are, for messages ("in ..."), or `None` if it has none. Looks
    /// without reading them (so without any keychain prompt).
    pub fn existing(dir: &Path) -> anyhow::Result<Option<String>> {
        match this_builds_keychain(dir)? {
            Some(kc) => Self::existing_for_keychain(dir, kc.as_ref()),
            None => Ok(present(&files(dir).0).then(|| format!("in {}", dir.display()))),
        }
    }

    /// `existing` for a build that keeps its keys in `kc`. Files an earlier build left are
    /// the keys until the daemon's next start moves them in, unless the keychain has them
    /// already (a move that stopped before removing the files).
    fn existing_for_keychain(dir: &Path, kc: &dyn Secrets) -> anyhow::Result<Option<String>> {
        let has = |name| kc.exists(name).map_err(|e| keychain_error("look for", e));
        if present(&files(dir).0) {
            // Files are keys whatever the keychain says: a search that fails isn't an error.
            if matches!((kc.exists(SIGN), kc.exists(BOX)), (Ok(true), Ok(true))) {
                return Ok(Some("in the login keychain".into()));
            }
            return Ok(Some(format!(
                "as key files in {}, moved into the login keychain when the daemon starts",
                dir.display()
            )));
        }
        if !has(SIGN)? {
            return Ok(None);
        }
        // The daemon can't start with half a pair, so it isn't reported as keys.
        if !has(BOX)? {
            bail!(
                "the login keychain has the host signing key of {} but not its box key",
                dir.display()
            );
        }
        Ok(Some("in the login keychain".into()))
    }

    /// Where `load` and `create` keep the keys of `dir`, for messages.
    pub fn location(dir: &Path) -> String {
        match crate::codesign::own() {
            crate::codesign::Signature::Team { .. } if cfg!(target_os = "macos") => {
                "the login keychain".into()
            }
            _ => dir.display().to_string(),
        }
    }

    /// The keys as files in `dir`. The signing key is written last, so without it there is no
    /// identity yet (a box key alone is left from an interrupted init).
    fn load_files(dir: &Path) -> anyhow::Result<Option<Self>> {
        let (sign, boxk) = files(dir);
        if !present(&sign) {
            return Ok(None);
        }
        Ok(Some(Self::from_keys(read_key(&sign)?, read_key(&boxk)?)))
    }

    #[cfg(any(not(target_os = "macos"), test))]
    fn create_files(dir: &Path) -> anyhow::Result<Self> {
        Self::create_files_unless(dir, || Ok(()))
    }

    /// New key files, unless there are keys: files, or what `elsewhere` finds (a signed
    /// build's keys for `dir`), looked for under the same lock.
    fn create_files_unless(
        dir: &Path,
        elsewhere: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        let (sign_path, box_path) = files(dir);
        let _lock = lock(dir)?;
        if present(&sign_path) {
            return Err(exist_error(format!(
                "host keys already exist in {}",
                dir.display()
            )));
        }
        elsewhere()?;
        let sign = SecretKey::generate_from_rng(&mut OsRng);
        let boxk = SecretKey::generate_from_rng(&mut OsRng);
        // The box key first: the signing key completes the identity.
        write_atomic(&box_path, &pem(&boxk)?)?;
        write_atomic(&sign_path, &pem(&sign)?)?;
        Ok(Self::from_keys(sign, boxk))
    }

    /// The keys in the keychain. Files an earlier build left in `dir` are moved there first:
    /// added, read back and compared, and only then overwritten and removed.
    fn load_from_keychain(dir: &Path, kc: &dyn Secrets) -> anyhow::Result<Option<Self>> {
        let _lock = lock(dir)?;
        let (sign_path, box_path) = files(dir);
        let read = |name| kc.get(name).map_err(|e| keychain_error("read", e));
        let stored_sign = read(SIGN)?;
        let Some(stored_sign) = stored_sign else {
            if !present(&sign_path) {
                return Ok(None);
            }
            return Self::import(dir, kc).map(Some);
        };
        let Some(stored_box) = read(BOX)? else {
            bail!(
                "the login keychain has the host signing key of {} but not its box key",
                dir.display()
            );
        };
        let keys = Self::from_keys(
            parse(&stored_sign, "the keychain's host signing key")?,
            parse(&stored_box, "the keychain's host box key")?,
        );
        // Files beside the keychain's keys are left by an import that stopped before removing
        // them (each file on its own: either may be gone, or overwritten and not removed).
        // The same key, or zeros, goes; anything else is a second identity that only the
        // user can choose between.
        // Every file is checked before any is removed.
        let sign_key = SecretKey::from(&keys.sign);
        let left: Vec<&PathBuf> = [(&sign_path, &sign_key), (&box_path, &keys.boxk)]
            .into_iter()
            .filter(|(path, _)| present(path))
            .map(|(path, key)| {
                if holds(path, key) {
                    Ok(path)
                } else {
                    Err(anyhow::anyhow!(
                        "{} differs from the host key in the login keychain; move it away to \
                         keep the keychain's keys (devices paired with the file's must pair again)",
                        path.display()
                    ))
                }
            })
            .collect::<anyhow::Result<_>>()?;
        for path in left {
            wipe(path)?;
            tracing::info!(path = %path.display(), "removed a host key file already in the keychain");
        }
        Ok(Some(keys))
    }

    fn import(dir: &Path, kc: &dyn Secrets) -> anyhow::Result<Self> {
        let (sign_path, box_path) = files(dir);
        let sign = read_key(&sign_path)?;
        let boxk = read_key(&box_path)?;
        Self::store(kc, &sign, &boxk).map_err(|e| keychain_error("move", e))?;
        wipe(&sign_path)?;
        wipe(&box_path)?;
        tracing::info!(dir = %dir.display(), "moved the host keys into the login keychain");
        Ok(Self::from_keys(sign, boxk))
    }

    /// Adds both keys (the box key first: the signing key completes the identity) and reads
    /// them back. A box key without a signing key is left from an interrupted run, and goes.
    fn store(kc: &dyn Secrets, sign: &SecretKey, boxk: &SecretKey) -> Result<(), String> {
        kc.delete(BOX)?;
        let box_pem = pem(boxk).map_err(|e| e.to_string())?;
        let sign_pem = pem(sign).map_err(|e| e.to_string())?;
        kc.add(BOX, box_pem.as_bytes())?;
        kc.add(SIGN, sign_pem.as_bytes())?;
        let back = |name, want: &SecretKey| -> Result<(), String> {
            let got = kc.get(name)?.ok_or("an added key can't be found")?;
            match parse(&got, name) {
                Ok(k) if k.to_bytes() == want.to_bytes() => Ok(()),
                _ => Err(format!("{name} reads back different from what was added")),
            }
        };
        back(BOX, boxk)?;
        back(SIGN, sign)
    }

    fn create_in_keychain(dir: &Path, kc: &dyn Secrets) -> anyhow::Result<Self> {
        let _lock = lock(dir)?;
        let (sign_path, box_path) = files(dir);
        if present(&sign_path) {
            return Err(exist_error(format!(
                "host keys already exist in {}; start the daemon to move them into the keychain",
                dir.display()
            )));
        }
        // A box key file with no signing key is left by an init that stopped: no identity,
        // as with files, and it would differ from the new keys at every start.
        if present(&box_path) {
            wipe(&box_path)?;
        }
        // Looked for, not read: no prompt.
        if kc.exists(SIGN).map_err(|e| keychain_error("look for", e))? {
            return Err(exist_error(
                "host keys already exist in the login keychain".into(),
            ));
        }
        let sign = SecretKey::generate_from_rng(&mut OsRng);
        let boxk = SecretKey::generate_from_rng(&mut OsRng);
        Self::store(kc, &sign, &boxk).map_err(|e| keychain_error("store", e))?;
        Ok(Self::from_keys(sign, boxk))
    }

    pub fn public(&self) -> [u8; 65] {
        pub_bytes(self.sign.verifying_key())
    }

    pub fn box_public(&self) -> [u8; 65] {
        denrei_proto::sealed::box_public(&self.boxk)
    }

    pub fn id_text(&self) -> String {
        encode_id(&self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keychain::Memory;

    #[test]
    fn create_load_and_refuse_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let k = HostKeys::create_files(dir.path()).unwrap();
        let l = HostKeys::load_files(dir.path()).unwrap().unwrap();
        assert_eq!(k.id, l.id);
        assert_eq!(k.box_public(), l.box_public());
        assert!(HostKeys::create_files(dir.path()).is_err());
        let mode = std::fs::metadata(dir.path().join("host_sign.pem"))
            .unwrap()
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
        assert!(
            HostKeys::load_files(tempfile::tempdir().unwrap().path())
                .unwrap()
                .is_none()
        );
        // An init interrupted after the box key: no identity yet, and init can redo it.
        let partial = tempfile::tempdir().unwrap();
        std::fs::write(partial.path().join("host_box.pem"), "partial").unwrap();
        assert!(HostKeys::load_files(partial.path()).unwrap().is_none());
        HostKeys::create_files(partial.path()).unwrap();
        assert!(HostKeys::load_files(partial.path()).unwrap().is_some());
        // A cargo build is unsigned: files it is.
        assert_eq!(
            HostKeys::location(dir.path()),
            dir.path().display().to_string()
        );
    }

    #[test]
    fn an_unsigned_build_makes_no_keys_beside_a_signed_builds() {
        let dir = tempfile::tempdir().unwrap();
        let kc = Memory::default();
        not_in_keychain(dir.path(), &kc).unwrap();
        HostKeys::create_in_keychain(dir.path(), &kc).unwrap();
        let err = not_in_keychain(dir.path(), &kc).unwrap_err().to_string();
        assert!(err.contains("in the login keychain"), "{err}");
        // A box key alone, from a signed run cut short, counts too.
        let lone = Memory::default();
        lone.add(BOX, b"x").unwrap();
        assert!(not_in_keychain(dir.path(), &lone).is_err());
        let err = HostKeys::create_files_unless(dir.path(), || not_in_keychain(dir.path(), &kc))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("in the login keychain"), "{err}");
        assert!(!files(dir.path()).1.exists());
        // Nor does a keychain that can't be searched.
        let locked = Memory {
            fail: Some("locked".into()),
            ..Memory::default()
        };
        let other = tempfile::tempdir().unwrap();
        assert!(
            HostKeys::create_files_unless(other.path(), || not_in_keychain(other.path(), &locked))
                .is_err()
        );
        HostKeys::create_files_unless(other.path(), || {
            not_in_keychain(other.path(), &Memory::default())
        })
        .unwrap();
    }

    #[test]
    fn an_import_cut_short_anywhere_is_finished() {
        let kc = Memory::default();
        let dir = tempfile::tempdir().unwrap();
        let k = HostKeys::create_in_keychain(dir.path(), &kc).unwrap();
        let (sign, boxk) = files(dir.path());
        let sign_pem = pem(&SecretKey::from(&k.sign)).unwrap();
        let box_pem = pem(&k.boxk).unwrap();
        // The signing key file overwritten but not removed, the box key file untouched.
        std::fs::write(&sign, vec![0; sign_pem.len()]).unwrap();
        std::fs::write(&boxk, &box_pem).unwrap();
        HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert!(!present(&sign) && !present(&boxk));
        // Only the box key file left.
        std::fs::write(&boxk, &box_pem).unwrap();
        HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert!(!present(&boxk));
        // An overwrite cut short: zeros, then the rest of the key.
        let mut half = sign_pem.clone().into_bytes();
        half[..40].fill(0);
        std::fs::write(&sign, &half).unwrap();
        HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert!(!present(&sign));
        // A box key file of another identity: an error, and nothing is removed, not even
        // the signing key file beside it that matches.
        std::fs::write(&sign, &sign_pem).unwrap();
        std::fs::write(
            &boxk,
            pem(&SecretKey::generate_from_rng(&mut OsRng)).unwrap(),
        )
        .unwrap();
        assert!(HostKeys::load_from_keychain(dir.path(), &kc).is_err());
        assert!(present(&boxk) && present(&sign));
        assert_eq!(std::fs::read_to_string(&sign).unwrap(), sign_pem);
    }

    #[test]
    fn a_linked_key_file_is_removed_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere.pem");
        std::fs::write(&elsewhere, "key").unwrap();
        let link = dir.path().join("link.pem");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        wipe(&link).unwrap();
        assert!(!present(&link));
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "key");
        let hard = dir.path().join("hard.pem");
        std::fs::hard_link(&elsewhere, &hard).unwrap();
        wipe(&hard).unwrap();
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "key");
        wipe(&elsewhere).unwrap();
        assert!(!present(&elsewhere));
    }

    #[test]
    fn init_says_where_the_keys_are() {
        let dir = tempfile::tempdir().unwrap();
        let kc = Memory::default();
        assert_eq!(
            HostKeys::existing_for_keychain(dir.path(), &kc).unwrap(),
            None
        );
        // Files a signed build hasn't moved yet are not said to be in the keychain.
        HostKeys::create_files(dir.path()).unwrap();
        let found = HostKeys::existing_for_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(
            found,
            format!(
                "as key files in {}, moved into the login keychain when the daemon starts",
                dir.path().display()
            )
        );
        let k = HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(
            HostKeys::existing_for_keychain(dir.path(), &kc)
                .unwrap()
                .unwrap(),
            "in the login keychain"
        );
        // A move that stopped before removing the files: the keychain's are the keys.
        write_atomic(
            &files(dir.path()).0,
            &pem(&SecretKey::from(&k.sign)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            HostKeys::existing_for_keychain(dir.path(), &kc)
                .unwrap()
                .unwrap(),
            "in the login keychain"
        );
        // Files beside a keychain that can't be searched are still keys.
        let locked = Memory {
            fail: Some("locked".into()),
            ..Memory::default()
        };
        assert!(
            HostKeys::existing_for_keychain(dir.path(), &locked)
                .unwrap()
                .unwrap()
                .starts_with("as key files in ")
        );
        // Half a pair isn't keys.
        let lone = Memory::default();
        lone.add(SIGN, b"x").unwrap();
        let empty = tempfile::tempdir().unwrap();
        assert!(HostKeys::existing_for_keychain(empty.path(), &lone).is_err());
        // A cargo build is unsigned: files in the data directory.
        assert_eq!(HostKeys::existing(empty.path()).unwrap(), None);
        HostKeys::create_files(empty.path()).unwrap();
        assert_eq!(
            HostKeys::existing(empty.path()).unwrap().unwrap(),
            format!("in {}", empty.path().display())
        );
    }

    #[test]
    fn files_move_into_the_keychain_once() {
        let dir = tempfile::tempdir().unwrap();
        let k = HostKeys::create_files(dir.path()).unwrap();
        let kc = Memory::default();
        let moved = HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(moved.id, k.id);
        assert_eq!(moved.box_public(), k.box_public());
        let (sign, boxk) = files(dir.path());
        assert!(!sign.exists() && !boxk.exists());
        assert_eq!(kc.items.lock().unwrap().len(), 2);
        // From now on, from the keychain.
        let again = HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(again.id, k.id);
        assert!(HostKeys::create_in_keychain(dir.path(), &kc).is_err());
    }

    #[test]
    fn a_keychain_that_cant_be_read_is_an_error_not_a_new_identity() {
        let dir = tempfile::tempdir().unwrap();
        HostKeys::create_files(dir.path()).unwrap();
        let locked = Memory {
            fail: Some("the login keychain is locked".into()),
            ..Memory::default()
        };
        let err = HostKeys::load_from_keychain(dir.path(), &locked)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("the login keychain is locked"), "{err}");
        assert!(err.contains("new keys are not made"), "{err}");
        // The files are still there.
        assert!(files(dir.path()).0.exists());
        // Nor does init make keys over a keychain it can't read.
        let empty = tempfile::tempdir().unwrap();
        assert!(HostKeys::create_in_keychain(empty.path(), &locked).is_err());
        // An import whose read back fails keeps the files.
        struct Lossy(Memory);
        impl Secrets for Lossy {
            fn get(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
                Ok(None)
            }
            fn add(&self, n: &str, d: &[u8]) -> Result<(), String> {
                self.0.add(n, d)
            }
            fn delete(&self, n: &str) -> Result<(), String> {
                self.0.delete(n)
            }
            fn exists(&self, n: &str) -> Result<bool, String> {
                self.0.exists(n)
            }
        }
        // `get` says nothing is there, so the load imports, and its read back finds nothing.
        assert!(HostKeys::load_from_keychain(dir.path(), &Lossy(Memory::default())).is_err());
        assert!(files(dir.path()).0.exists() && files(dir.path()).1.exists());
    }

    #[test]
    fn keys_are_made_in_the_keychain_only_where_there_are_none() {
        let dir = tempfile::tempdir().unwrap();
        let kc = Memory::default();
        assert!(
            HostKeys::load_from_keychain(dir.path(), &kc)
                .unwrap()
                .is_none()
        );
        // A box key alone is left from an interrupted run: replaced.
        kc.add(BOX, b"partial").unwrap();
        let k = HostKeys::create_in_keychain(dir.path(), &kc).unwrap();
        let l = HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!((k.id, k.box_public()), (l.id, l.box_public()));
        let err = HostKeys::create_in_keychain(dir.path(), &kc).err().unwrap();
        assert!(err.downcast_ref::<KeysExist>().is_some(), "{err}");
        assert!(!files(dir.path()).0.exists());
        // Files beside a keychain without keys: init leaves them for the daemon to move.
        let other = tempfile::tempdir().unwrap();
        HostKeys::create_files(other.path()).unwrap();
        assert!(HostKeys::create_in_keychain(other.path(), &Memory::default()).is_err());
        // A box key file alone is from an init that stopped: it goes, so the next start
        // doesn't find it differing from the new keys.
        let partial = tempfile::tempdir().unwrap();
        std::fs::write(files(partial.path()).1, "partial").unwrap();
        let kc = Memory::default();
        HostKeys::create_in_keychain(partial.path(), &kc).unwrap();
        assert!(!present(&files(partial.path()).1));
        HostKeys::load_from_keychain(partial.path(), &kc)
            .unwrap()
            .unwrap();
    }

    #[test]
    fn a_key_file_that_cant_be_overwritten_is_kept_and_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host_sign.pem");
        std::fs::write(&path, "key").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(wipe(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "key");
        // A FIFO is not read (which would wait for a writer), so it holds no key.
        let fifo = dir.path().join("host_box.pem");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(!holds(&fifo, &SecretKey::generate_from_rng(&mut OsRng)));
    }

    #[test]
    fn files_that_differ_from_the_keychain_are_not_chosen_between() {
        let dir = tempfile::tempdir().unwrap();
        let kc = Memory::default();
        let k = HostKeys::create_in_keychain(dir.path(), &kc).unwrap();
        // The same keys as files (an import that stopped before removing them): removed.
        write_atomic(
            &files(dir.path()).0,
            &pem(&SecretKey::from(&k.sign)).unwrap(),
        )
        .unwrap();
        write_atomic(&files(dir.path()).1, &pem(&k.boxk).unwrap()).unwrap();
        let l = HostKeys::load_from_keychain(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(l.id, k.id);
        assert!(!files(dir.path()).0.exists());
        // Other keys: an error, and both stay.
        HostKeys::create_files(dir.path()).unwrap();
        let err = HostKeys::load_from_keychain(dir.path(), &kc)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("differ"), "{err}");
        assert!(files(dir.path()).0.exists());
        assert_eq!(kc.items.lock().unwrap().len(), 2);
    }
}
