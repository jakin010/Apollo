/// The claim a runner's write requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fence<'a> {
    /// Only while the task's claim is this token.
    Claim(&'a str),
    /// Whatever the claim: a user's cancel, a planted row, a test.
    Unchecked,
}

impl<'a> Fence<'a> {
    /// The token, if the write is fenced.
    pub fn token(self) -> Option<&'a str> {
        match self {
            Fence::Claim(token) => Some(token),
            Fence::Unchecked => None,
        }
    }
}
