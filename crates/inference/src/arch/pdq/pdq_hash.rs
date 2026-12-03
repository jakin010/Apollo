use std::fmt;
use std::str::FromStr;

use apollo_domain::PdqHex;

/// A 256-bit PDQ hash. Bit `16 * i + j` is DCT coefficient `(i, j)`; word 0
/// holds bits 0–63.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PdqHash(pub [u64; 4]);

impl PdqHash {
    /// Bits that differ (0 to 256).
    pub fn distance(&self, other: &PdqHash) -> u32 {
        self.0
            .iter()
            .zip(&other.0)
            .map(|(a, b)| (a ^ b).count_ones())
            .sum()
    }

    pub(super) fn set(&mut self, bit: usize) {
        self.0[bit / 64] |= 1 << (bit % 64);
    }
}

impl fmt::Display for PdqHash {
    /// 64 lowercase hex digits, most significant first.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for word in self.0.iter().rev() {
            write!(f, "{word:016x}")?;
        }
        Ok(())
    }
}

impl FromStr for PdqHash {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        s.parse::<PdqHex>()
            .map(|hex| PdqHash::from(&hex))
            .map_err(|e| format!("'{s}' is {e}"))
    }
}

impl From<&PdqHex> for PdqHash {
    fn from(hex: &PdqHex) -> Self {
        let mut words = [0u64; 4];
        for (i, digit) in hex.as_str().bytes().enumerate() {
            // Lowercase hex digits only.
            let value = match digit {
                b'0'..=b'9' => digit - b'0',
                _ => digit - b'a' + 10,
            };
            let word = &mut words[3 - i / 16];
            *word = *word << 4 | u64::from(value);
        }
        PdqHash(words)
    }
}
