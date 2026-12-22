//! The random sample of labels that a person checks. The same task always
//! gives the same sample.

mod audit_draw;
mod audit_key;

#[cfg(test)]
mod tests;

pub(crate) use audit_draw::AuditDraw;
pub use audit_key::AuditKey;
