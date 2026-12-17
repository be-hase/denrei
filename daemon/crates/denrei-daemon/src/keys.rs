//! The host's long-term keys (docs/spec/06-security.md#keys): a signing key that is the
//! host's identity and a box key that devices seal messages to. Both are P-256 and stored as
//! PKCS#8 PEM files readable only by the user.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use denrei_proto::ids::{Id, encode_id, id_of, pub_bytes};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rand_core::OsRng;

pub struct HostKeys {
    pub sign: SigningKey,
    pub boxk: SecretKey,
    pub id: Id,
}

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
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

fn read_key(path: &Path) -> anyhow::Result<SecretKey> {
    let pem =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    SecretKey::from_pkcs8_pem(&pem)
        .map_err(|_| anyhow::anyhow!("{} is not a P-256 private key", path.display()))
}

impl HostKeys {
    /// The keys in `dir`, or `None` before `denrei init`. The signing key is written last, so
    /// without it there is no identity yet (a box key alone is left from an interrupted init).
    pub fn load(dir: &Path) -> anyhow::Result<Option<Self>> {
        let (sign, boxk) = files(dir);
        if !sign.exists() {
            return Ok(None);
        }
        let sign = SigningKey::from(read_key(&sign)?);
        let boxk = read_key(&boxk)?;
        let id = id_of(sign.verifying_key());
        Ok(Some(Self { sign, boxk, id }))
    }

    /// Creates new keys. Refuses to replace existing ones: that would orphan every device.
    pub fn create(dir: &Path) -> anyhow::Result<Self> {
        let (sign_path, box_path) = files(dir);
        // One init at a time: two would mix their keys.
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join(".init.lock"))
            .with_context(|| format!("cannot create a lock in {}", dir.display()))?;
        lock.lock().context("cannot lock the key directory")?;
        if sign_path.exists() {
            bail!("host keys already exist in {}", dir.display());
        }
        let sign = SecretKey::random(&mut OsRng);
        let boxk = SecretKey::random(&mut OsRng);
        // The box key first: the signing key completes the identity.
        write_atomic(&box_path, &boxk.to_pkcs8_pem(LineEnding::LF)?)?;
        write_atomic(&sign_path, &sign.to_pkcs8_pem(LineEnding::LF)?)?;
        let sign = SigningKey::from(sign);
        let id = id_of(sign.verifying_key());
        Ok(Self { sign, boxk, id })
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

    #[test]
    fn create_load_and_refuse_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let k = HostKeys::create(dir.path()).unwrap();
        let l = HostKeys::load(dir.path()).unwrap().unwrap();
        assert_eq!(k.id, l.id);
        assert_eq!(k.box_public(), l.box_public());
        assert!(HostKeys::create(dir.path()).is_err());
        let mode = std::fs::metadata(dir.path().join("host_sign.pem"))
            .unwrap()
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
        assert!(
            HostKeys::load(tempfile::tempdir().unwrap().path())
                .unwrap()
                .is_none()
        );
        // An init interrupted after the box key: no identity yet, and init can redo it.
        let partial = tempfile::tempdir().unwrap();
        std::fs::write(partial.path().join("host_box.pem"), "partial").unwrap();
        assert!(HostKeys::load(partial.path()).unwrap().is_none());
        HostKeys::create(partial.path()).unwrap();
        assert!(HostKeys::load(partial.path()).unwrap().is_some());
    }
}
