//! The host's long-term keys (docs/spec/06-security.md#keys): a signing key that is the
//! host's identity and a box key that devices seal messages to. Both are P-256 and stored as
//! PKCS#8 PEM files readable only by the user.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rand_core::OsRng;
use rca_proto::ids::{Id, encode_id, id_of, pub_bytes};

pub struct HostKeys {
    pub sign: SigningKey,
    pub boxk: SecretKey,
    pub id: Id,
}

fn files(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("host_sign.pem"), dir.join("host_box.pem"))
}

fn write_new(path: &Path, pem: &str) -> anyhow::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    f.write_all(pem.as_bytes())?;
    f.sync_all()?;
    Ok(())
}

fn read_key(path: &Path) -> anyhow::Result<SecretKey> {
    let pem =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    SecretKey::from_pkcs8_pem(&pem)
        .map_err(|_| anyhow::anyhow!("{} is not a P-256 private key", path.display()))
}

impl HostKeys {
    /// The keys in `dir`, or `None` before `rca init`.
    pub fn load(dir: &Path) -> anyhow::Result<Option<Self>> {
        let (sign, boxk) = files(dir);
        if !sign.exists() && !boxk.exists() {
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
        if sign_path.exists() || box_path.exists() {
            bail!("host keys already exist in {}", dir.display());
        }
        let sign = SecretKey::random(&mut OsRng);
        let boxk = SecretKey::random(&mut OsRng);
        write_new(&sign_path, &sign.to_pkcs8_pem(LineEnding::LF)?)?;
        write_new(&box_path, &boxk.to_pkcs8_pem(LineEnding::LF)?)?;
        let sign = SigningKey::from(sign);
        let id = id_of(sign.verifying_key());
        Ok(Self { sign, boxk, id })
    }

    pub fn public(&self) -> [u8; 65] {
        pub_bytes(self.sign.verifying_key())
    }

    pub fn box_public(&self) -> [u8; 65] {
        rca_proto::sealed::box_public(&self.boxk)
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
    }
}
