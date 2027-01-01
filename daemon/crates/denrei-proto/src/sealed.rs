//! Sealed one-shot messages (docs/spec/06-security.md#sealed-messages).
//!
//! HPKE base mode (RFC 9180) with DHKEM(P-256, HKDF-SHA256), HKDF-SHA256 and AES-256-GCM.
//!
//! ```text
//! sealed    = enc(65) || HPKE ciphertext
//! plaintext = len(u32 BE) || payload || ECDSA signature(64) over info || payload
//! info      = "denrei-sealed/1" || host_id || device_id    (device → host, signed by the device)
//!           = "denrei-push/1"   || host_id || device_id    (host → device, signed by the host)
//!           = "denrei-notify/1" || host_id || device_id    (host → the device's notification
//!                                                           key, signed by the host)
//! ```

use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::kem::DhP256HkdfSha256;
use hpke::{Deserializable, Kem as _, OpModeR, OpModeS, Serializable};
use p256::ecdsa::VerifyingKey;
use rand_core::CryptoRng;

use crate::ProtoError;
use crate::ids::{Id, Signer, verify};

type Kem = DhP256HkdfSha256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Device → host: a command.
    Command,
    /// Host → device: a reply through the relay.
    Push,
    /// Host → device: what a notification says, to the device's notification key.
    Notify,
}

pub fn info(kind: Kind, host_id: &Id, device_id: &Id) -> Vec<u8> {
    let label: &[u8] = match kind {
        Kind::Command => b"denrei-sealed/1",
        Kind::Push => b"denrei-push/1",
        Kind::Notify => b"denrei-notify/1",
    };
    [label, host_id, device_id].concat()
}

/// HPKE single-shot seal to a P-256 public key (65-byte SEC1).
pub fn hpke_seal(
    recipient: &[u8],
    info: &[u8],
    plaintext: &[u8],
    rng: &mut impl CryptoRng,
) -> Result<Vec<u8>, ProtoError> {
    crate::ids::parse_pub(recipient)?;
    let pk = <Kem as hpke::Kem>::PublicKey::from_bytes(recipient)
        .map_err(|_| ProtoError::Encoding("public key"))?;
    let (enc, ct) = hpke::single_shot_seal_with_rng::<AesGcm256, HkdfSha256, Kem>(
        &OpModeS::Base,
        &pk,
        info,
        plaintext,
        b"",
        rng,
    )
    .map_err(|_| ProtoError::Crypto)?;
    Ok([enc.to_bytes().as_slice(), &ct].concat())
}

/// The encapsulated key and the ciphertext of a sealed message.
pub(crate) fn split_sealed(sealed: &[u8]) -> Result<(&[u8], &[u8]), ProtoError> {
    if sealed.len() < 65 + 16 {
        return Err(ProtoError::Malformed("sealed"));
    }
    Ok(sealed.split_at(65))
}

/// The payload and the signature of an opened message.
fn split_plaintext(pt: &[u8]) -> Result<(&[u8], &[u8]), ProtoError> {
    if pt.len() < 4 + 64 {
        return Err(ProtoError::Malformed("sealed plaintext"));
    }
    let len = u32::from_be_bytes(pt[..4].try_into().expect("4 bytes")) as usize;
    if len != pt.len() - 4 - 64 {
        return Err(ProtoError::Malformed("sealed plaintext"));
    }
    Ok((&pt[4..4 + len], &pt[4 + len..]))
}

/// HPKE single-shot open with a P-256 private key (32-byte scalar).
pub fn hpke_open(
    recipient_secret: &[u8],
    info: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, ProtoError> {
    let (enc, ct) = split_sealed(sealed)?;
    let sk = <Kem as hpke::Kem>::PrivateKey::from_bytes(recipient_secret)
        .map_err(|_| ProtoError::Encoding("private key"))?;
    if enc[0] != 0x04 {
        return Err(ProtoError::Malformed("enc"));
    }
    let enc = <Kem as hpke::Kem>::EncappedKey::from_bytes(enc)
        .map_err(|_| ProtoError::Malformed("enc"))?;
    hpke::single_shot_open::<AesGcm256, HkdfSha256, Kem>(&OpModeR::Base, &sk, &enc, info, ct, b"")
        .map_err(|_| ProtoError::Crypto)
}

/// Seals a signed payload.
pub fn seal(
    kind: Kind,
    host_id: &Id,
    device_id: &Id,
    signer: &dyn Signer,
    recipient_box: &[u8],
    payload: &[u8],
    rng: &mut impl CryptoRng,
) -> Result<Vec<u8>, ProtoError> {
    let info = info(kind, host_id, device_id);
    let sig = signer.sign_message(&[info.as_slice(), payload].concat())?;
    let len = u32::try_from(payload.len()).map_err(|_| ProtoError::TooLarge)?;
    let plaintext = [len.to_be_bytes().as_slice(), payload, &sig].concat();
    hpke_seal(recipient_box, &info, &plaintext, rng)
}

/// Opens a signed payload and checks the sender's signature. The sender must be the party
/// whose id is in `info`: the device for commands, the host for replies and notifications.
pub fn open(
    kind: Kind,
    host_id: &Id,
    device_id: &Id,
    sender: &VerifyingKey,
    recipient_box_secret: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, ProtoError> {
    let sender_id = match kind {
        Kind::Command => device_id,
        Kind::Push | Kind::Notify => host_id,
    };
    if crate::ids::id_of(sender) != *sender_id {
        return Err(ProtoError::BadSignature);
    }
    let info = info(kind, host_id, device_id);
    let pt = hpke_open(recipient_box_secret, &info, sealed)?;
    let (payload, sig) = split_plaintext(&pt)?;
    verify(sender, &[info.as_slice(), payload].concat(), sig)?;
    Ok(payload.to_vec())
}

/// Public part of a box key, as 65-byte SEC1.
pub fn box_public(secret: &p256::SecretKey) -> [u8; 65] {
    crate::ids::pub_bytes(&VerifyingKey::from(secret.public_key()))
}

#[allow(dead_code)]
fn _kem_name() -> u16 {
    Kem::KEM_ID
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::id_of;
    use crate::rng::OsRng;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::Generate;

    #[test]
    fn command_round_trip() {
        let host_sign = SigningKey::generate_from_rng(&mut OsRng);
        let host_box = p256::SecretKey::generate_from_rng(&mut OsRng);
        let device = SigningKey::generate_from_rng(&mut OsRng);
        let (h, d) = (
            id_of(host_sign.verifying_key()),
            id_of(device.verifying_key()),
        );
        let sealed = seal(
            Kind::Command,
            &h,
            &d,
            &device,
            &box_public(&host_box),
            b"{\"op\":\"turn.stop\"}",
            &mut OsRng,
        )
        .unwrap();
        let out = open(
            Kind::Command,
            &h,
            &d,
            device.verifying_key(),
            &host_box.to_bytes(),
            &sealed,
        )
        .unwrap();
        assert_eq!(out, b"{\"op\":\"turn.stop\"}");
        // Bound to the ids and to the signer.
        assert!(
            open(
                Kind::Command,
                &d,
                &h,
                device.verifying_key(),
                &host_box.to_bytes(),
                &sealed
            )
            .is_err()
        );
        assert!(
            open(
                Kind::Push,
                &h,
                &d,
                device.verifying_key(),
                &host_box.to_bytes(),
                &sealed
            )
            .is_err()
        );
        assert!(
            open(
                Kind::Command,
                &h,
                &d,
                host_sign.verifying_key(),
                &host_box.to_bytes(),
                &sealed
            )
            .is_err()
        );
    }
}
