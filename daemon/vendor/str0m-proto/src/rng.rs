// denrei patch: every value comes from the operating system's CSPRNG (getrandom) instead of
// fastrand. This covers the ICE agent's STUN transaction ids, its role tie-breaker and the
// random ids str0m generates. See the workspace Cargo.toml.
pub struct NonCryptographicRng;

fn fill<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the OS random source is available");
    b
}

impl NonCryptographicRng {
    #[inline(always)]
    pub fn u8() -> u8 {
        fill::<1>()[0]
    }

    #[inline(always)]
    pub fn u16() -> u16 {
        u16::from_ne_bytes(fill())
    }

    #[inline(always)]
    pub fn u32() -> u32 {
        u32::from_ne_bytes(fill())
    }

    #[inline(always)]
    pub fn u64() -> u64 {
        u64::from_ne_bytes(fill())
    }

    /// Uniform in [0, 1), from 24 random bits.
    #[inline(always)]
    pub fn f32() -> f32 {
        (Self::u32() >> 8) as f32 / (1u32 << 24) as f32
    }
}
