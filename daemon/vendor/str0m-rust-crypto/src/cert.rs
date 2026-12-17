//! Self-signed ECDSA P-256 certificate without aws-lc (denrei patch: see the workspace Cargo.toml).

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::EncodePrivateKey;
use rcgen::{CertificateParams, DistinguishedName, DnType, IsCa, PKCS_ECDSA_P256_SHA256};
use str0m_proto::crypto::dtls::DtlsCert;

struct P256Key {
    sk: SigningKey,
    public: Vec<u8>,
}

impl rcgen::PublicKeyData for P256Key {
    fn der_bytes(&self) -> &[u8] {
        &self.public
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for P256Key {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let sig: Signature = self.sk.sign(msg);
        Ok(sig.to_der().as_bytes().to_vec())
    }
}

pub(crate) fn generate() -> Result<DtlsCert, String> {
    let sk = loop {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).map_err(|e| e.to_string())?;
        if let Ok(k) = SigningKey::from_slice(&b) {
            break k;
        }
    };
    let public = sk.verifying_key().to_sec1_point(false).as_bytes().to_vec();
    let private_key = sk.to_pkcs8_der().map_err(|e| e.to_string())?.as_bytes().to_vec();
    let key = P256Key { sk, public };

    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "denrei");
    params.distinguished_name = dn;
    params.is_ca = IsCa::NoCa;
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + time::Duration::days(365);
    let mut serial = [0u8; 16];
    getrandom::fill(&mut serial).map_err(|e| e.to_string())?;
    serial[0] &= 0x7f;
    params.serial_number = Some(serial.to_vec().into());
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    Ok(DtlsCert { certificate: cert.der().to_vec(), private_key })
}
