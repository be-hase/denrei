//! Kani proofs of the ids' text form (docs/model/kani.md).

use super::*;

/// Any 26 ASCII characters: one that is taken encodes back to itself in lowercase, so an id
/// has one lowercase form.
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
