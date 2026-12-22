//! Cooperative cancellation of a run: a token its loops check between steps.

mod cancel_token;

#[cfg(test)]
mod tests;

pub use cancel_token::CancelToken;
