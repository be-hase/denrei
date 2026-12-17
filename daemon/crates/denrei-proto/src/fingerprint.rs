//! The six words compared on the Mac and the phone during pairing.

use crate::ids::sha256;

const WORDS: &str = include_str!("../../../../protocol/fingerprint-words.txt");

/// Six words from `SHA-256("denrei-fingerprint/1" || th3)`, one per byte.
pub fn words(th3: &[u8; 32]) -> [&'static str; 6] {
    let list: Vec<&'static str> = WORDS.lines().collect();
    assert_eq!(list.len(), 256, "fingerprint word list must have 256 words");
    let h = sha256(&[b"denrei-fingerprint/1", th3]);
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

    /// The list has 256 different words, so each value of a byte can have its own, and six
    /// words tell 2^48 fingerprints apart.
    #[test]
    fn the_words_are_all_different() {
        let words: std::collections::HashSet<&str> = super::WORDS.lines().collect();
        assert_eq!((words.len(), super::WORDS.lines().count()), (256, 256));
        assert!(
            words
                .iter()
                .all(|w| w.bytes().all(|b| b.is_ascii_lowercase()) && !w.is_empty())
        );
    }
}
