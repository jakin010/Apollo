use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// What `apollo drain` (or `--undo`) did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DrainOutcome {
    /// Out of rotation now.
    pub drained: bool,
    /// Whether this request changed that.
    pub changed: bool,
    /// The phase now: `serving`, or `starting`, `draining` or `stopping`.
    pub phase: String,
    /// Ready for work now (what `/readyz` answers).
    pub ready: bool,
}

impl DrainOutcome {
    /// Human-readable, as printed by `apollo drain`.
    pub(crate) fn render(&self) -> String {
        let mut out = String::from(match (self.drained, self.changed) {
            (true, true) => "drained\n",
            (true, false) => "already drained\n",
            (false, true) => "undrained\n",
            (false, false) => "not drained\n",
        });
        if self.drained {
            out.push_str(
                "  /readyz fails and the weight is 0, so load balancers send it no new work; \
             it still serves what it is sent, and takes no work over from other instances\n  \
             undo with `apollo drain --undo`\n",
            );
        } else if self.ready {
            out.push_str("  ready for work\n");
        } else {
            // Writing to a String cannot fail.
            let _ = writeln!(out, "  not ready: {}", self.phase);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(drained: bool, changed: bool, phase: &str, ready: bool) -> DrainOutcome {
        DrainOutcome {
            drained,
            changed,
            phase: phase.into(),
            ready,
        }
    }

    #[test]
    fn renders_what_changed() {
        let drained = outcome(true, true, "serving", false).render();
        assert!(drained.starts_with("drained\n  /readyz fails"), "{drained}");
        assert!(
            drained.ends_with("\n  undo with `apollo drain --undo`\n"),
            "{drained}"
        );
        assert!(
            outcome(true, false, "serving", false)
                .render()
                .starts_with("already drained\n")
        );
        assert_eq!(
            outcome(false, true, "serving", true).render(),
            "undrained\n  ready for work\n"
        );
        assert_eq!(
            outcome(false, false, "serving", true).render(),
            "not drained\n  ready for work\n"
        );
        // Undone while a stop drains it: not ready all the same.
        assert_eq!(
            outcome(false, true, "draining", false).render(),
            "undrained\n  not ready: draining\n"
        );
    }
}
