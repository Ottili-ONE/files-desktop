//! Randomness from one number. The same number gives the same run on every machine.

pub struct Chance(u64);

impl Chance {
    pub fn new(seed: u64) -> Self { Chance(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03) }
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// A number below `n`.
    pub fn below(&mut self, n: usize) -> usize { if n == 0 { 0 } else { (self.next() % n as u64) as usize } }
    /// True `n` times out of a hundred.
    pub fn percent(&mut self, n: usize) -> bool { self.below(100) < n }
    pub fn pick<'a, T>(&mut self, all: &'a [T]) -> Option<&'a T> { if all.is_empty() { None } else { let at = self.below(all.len()); Some(&all[at]) } }
}
