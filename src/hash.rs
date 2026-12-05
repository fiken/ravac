use std::hash::{BuildHasherDefault, Hasher};

pub type BuildFx = BuildHasherDefault<FxHasher>;
pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildFx>;
pub type HashSet<T> = std::collections::HashSet<T, BuildFx>;

const SEED: u64 = 0xf135_7aea_2e62_a9c5;

/// Rask, ikke-kryptografisk hash for kompilatorens interne tabeller. Rekkefølgen er
/// deterministisk mellom kjøringer.
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().unwrap()));
        }
        let rest = chunks.remainder();
        // Samme ord som en nullfylt kopi av resten, men uten `memcpy` med variabel lengde.
        let n = rest.len();
        if n >= 4 {
            let low = u64::from(u32::from_le_bytes(rest[..4].try_into().unwrap()));
            let high = u64::from(u32::from_le_bytes(rest[n - 4..].try_into().unwrap()));
            self.add(low | high << ((n - 4) * 8));
        } else if n > 0 {
            let word = u64::from(rest[0])
                | u64::from(rest[n / 2]) << (n / 2 * 8)
                | u64::from(rest[n - 1]) << ((n - 1) * 8);
            self.add(word);
        }
    }
    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }
    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.add(u64::from(value));
    }
    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }
    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }
    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.hash.rotate_left(26)
    }
}

#[cfg(test)]
mod tests {
    use super::FxHasher;
    use std::hash::Hasher;

    #[test]
    fn tail_matches_zero_padded_word() {
        let bytes: Vec<u8> = (0..24u8).map(|i| i.wrapping_mul(37) ^ 0xa5).collect();
        for len in 0..=bytes.len() {
            let bytes = &bytes[..len];
            let mut expected = FxHasher::default();
            let mut chunks = bytes.chunks_exact(8);
            for chunk in &mut chunks {
                expected.add(u64::from_le_bytes(chunk.try_into().unwrap()));
            }
            if !chunks.remainder().is_empty() {
                let mut word = [0; 8];
                word[..chunks.remainder().len()].copy_from_slice(chunks.remainder());
                expected.add(u64::from_le_bytes(word));
            }
            let mut actual = FxHasher::default();
            actual.write(bytes);
            assert_eq!(actual.finish(), expected.finish(), "length {len}");
        }
    }
}
