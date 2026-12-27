//! Names and who they stand for: an instance, and the tokens no longer valid.

mod name;
mod revocation;

pub(crate) use name::Name;
pub use name::ParseNameError;
pub use revocation::Revocation;
