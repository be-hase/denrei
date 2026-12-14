//! The six words compared on the Mac and the phone during pairing.

use crate::ids::sha256;

const WORDS: &str = include_str!("../../../../protocol/fingerprint-words.txt");

/// Six words from `SHA-256("rca-fingerprint/1" || th3)`, one per byte.
pub fn words(th3: &[u8; 32]) -> [&'static str; 6] {
    let list: Vec<&'static str> = WORDS.lines().collect();
    assert_eq!(list.len(), 256, "fingerprint word list must have 256 words");
    let h = sha256(&[b"rca-fingerprint/1", th3]);
    std::array::from_fn(|i| list[h[i] as usize])
}

#[cfg(test)]
mod tests {
    #[test]
    fn six_words() {
        let w = super::words(&[0u8; 32]);
        assert!(w.iter().all(|s| !s.is_empty()));
        assert_ne!(super::words(&[1u8; 32]), w);
    }
}
