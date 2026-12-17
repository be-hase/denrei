//! Kani proofs of the ids' text form (docs/model/kani.md).

use super::*;

/// Any 26 ASCII characters: a text that is taken encodes back to itself in lowercase, so only
/// one lowercase text gives an id. [`ids_round_trip`] shows that this one is taken.
#[kani::proof]
#[kani::unwind(27)]
fn ids_have_one_lowercase_form() {
    let text: [u8; 26] = kani::any();
    kani::assume(text.is_ascii());
    // SAFETY: ASCII is UTF-8.
    let s = unsafe { std::str::from_utf8_unchecked(&text) };
    if let Ok(id) = decode_id(s) {
        let back = encode_id(&id);
        assert!(back.as_bytes() == text.map(|b| b.to_ascii_lowercase()));
        kani::cover!();
        std::mem::forget(back);
    } else {
        kani::cover!();
    }
}

/// Every id is read back from its text.
#[kani::proof]
#[kani::unwind(27)]
fn ids_round_trip() {
    let id: Id = kani::any();
    let text = encode_id(&id);
    assert!(text.len() == 26 && text.is_ascii());
    let back = decode_id(&text);
    assert!(matches!(&back, Ok(b) if *b == id));
    kani::cover!();
    std::mem::forget((text, back));
}
