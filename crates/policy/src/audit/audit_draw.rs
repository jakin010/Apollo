/// A label's place in the audit lottery: evenly spread from 0 up to, but
/// never, 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AuditDraw(pub(super) f64);

impl AuditDraw {
    /// Uses 53 bits, all that an `f64` holds: with more, the highest ones would
    /// round up to 1.
    pub(super) fn from_hash(hash: &blake3::Hash) -> Self {
        let [a, b, c, d, e, f, g, h, ..] = *hash.as_bytes();
        let bits = u64::from_le_bytes([a, b, c, d, e, f, g, h]) >> 11;
        Self(bits as f64 / (1_u64 << 53) as f64)
    }

    /// Whether a label drawn with this probability is in the sample: always at
    /// 1, never at 0.
    pub(crate) fn is_marked(self, probability: f64) -> bool {
        self.0 < probability
    }
}
