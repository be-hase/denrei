//! Kani proofs of the length-prefixed fields of what an owner signs (docs/model/kani.md).

use super::*;

/// Up to `N` bytes as text. `lp` and its callers only copy them.
///
/// SAFETY: ASCII is UTF-8.
fn any_text<const N: usize>(bytes: &[u8; N]) -> &str {
    let len: usize = kani::any();
    kani::assume(len <= N && bytes.is_ascii());
    unsafe { std::str::from_utf8_unchecked(&bytes[..len]) }
}

/// Two messages are the same bytes only if every field is the same: no part of a field can
/// pass for a part of its neighbour.
#[kani::proof]
#[kani::unwind(10)]
fn lp_fields_do_not_run_together() {
    let bytes: [[u8; 2]; 4] = kani::any();
    let [a, b, c, d] = [0, 1, 2, 3].map(|i| any_text(&bytes[i]));
    let (mut x, mut y) = (Vec::with_capacity(8), Vec::with_capacity(8));
    lp(&mut x, a).unwrap();
    lp(&mut x, b).unwrap();
    lp(&mut y, c).unwrap();
    lp(&mut y, d).unwrap();
    assert!((x == y) == (a == c && b == d));
    kani::cover!(x == y && a.len() == 2 && b.len() == 2);
    kani::cover!(x != y && x.len() == y.len() && a.len() != c.len());
    std::mem::forget((x, y));
}
