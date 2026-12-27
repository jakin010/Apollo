use std::fmt;
use std::ops::Range;
use std::str::FromStr;

/// Who holds a task's claim. Its text is stored in `claimed_by`:
/// `main:<name>/<process>` or `helper:<name>/<session>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Holder {
    /// A main for itself; `process` is new at each of its starts.
    Main { name: String, process: String },
    /// A helper, through a main; `session` is new each time it joins.
    Helper { name: String, session: String },
}

impl Holder {
    /// The machine without its run: `main:<name>` or `helper:<name>`.
    pub(crate) fn server(&self) -> String {
        match self {
            Self::Main { name, .. } => format!("main:{name}"),
            Self::Helper { name, .. } => format!("helper:{name}"),
        }
    }

    /// From the first text of a main to before the first one behind them: `;`
    /// is the character after `:`.
    pub(crate) fn texts_of_mains() -> Range<String> {
        "main:".to_string().."main;".to_string()
    }

    /// The texts of every session of the helper `name`, as a range: `0` is the
    /// character after `/`. So `gpu-10` isn't in that of `gpu-1`.
    pub(crate) fn texts_of_helper(name: &str) -> Range<String> {
        format!("helper:{name}/")..format!("helper:{name}0")
    }
}

impl FromStr for Holder {
    type Err = ParseHolderError;

    fn from_str(s: &str) -> Result<Self, ParseHolderError> {
        let refused = || ParseHolderError(s.to_string());
        let (kind, rest) = s.split_once(':').ok_or_else(refused)?;
        // At the last `/`: the name comes from a config, the part behind it is
        // one Apollo made up.
        let (name, run) = rest
            .rsplit_once('/')
            .filter(|(name, run)| !name.is_empty() && !run.is_empty())
            .ok_or_else(refused)?;
        let (name, run) = (name.to_string(), run.to_string());
        match kind {
            "main" => Ok(Self::Main { name, process: run }),
            "helper" => Ok(Self::Helper { name, session: run }),
            _ => Err(refused()),
        }
    }
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Main { name, process } => write!(f, "main:{name}/{process}"),
            Self::Helper { name, session } => write!(f, "helper:{name}/{session}"),
        }
    }
}

/// The text names no holder of a claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseHolderError(String);

impl fmt::Display for ParseHolderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "claim holder `{}` is invalid: use `main:<name>/<process>` or `helper:<name>/<session>`",
            self.0
        )
    }
}

impl std::error::Error for ParseHolderError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_of_texts_holds_every_holder_it_is_about_and_no_other() {
        let mains = Holder::texts_of_mains();
        let gpu_1 = Holder::texts_of_helper("gpu-1");
        for (text, a_main, of_gpu_1) in [
            ("main:a/p1", true, false),
            ("main:gpu-1/p1", true, false),
            ("main:", true, false),
            ("main", false, false),
            ("mains:a/p1", false, false),
            ("helper:gpu-1/s1", false, true),
            ("helper:gpu-1/~", false, true),
            ("helper:gpu-1", false, false),
            ("helper:gpu-10/s1", false, false),
            ("helper:gpu-1.b/s1", false, false),
            ("helper:gpu-1-b/s1", false, false),
            ("helper:gpu-2/s1", false, false),
            ("", false, false),
        ] {
            let text = text.to_string();
            assert_eq!(mains.contains(&text), a_main, "{text}");
            assert_eq!(gpu_1.contains(&text), of_gpu_1, "{text}");
        }
    }

    #[test]
    fn a_holder_reads_back_from_its_text_also_with_dots_and_dashes_in_the_name() {
        let main = |name: &str, process: &str| Holder::Main {
            name: name.into(),
            process: process.into(),
        };
        let helper = |name: &str, session: &str| Holder::Helper {
            name: name.into(),
            session: session.into(),
        };
        for (holder, text) in [
            (main("a", "p1"), "main:a/p1"),
            (
                main("main-a.example_1", "0b-1f"),
                "main:main-a.example_1/0b-1f",
            ),
            (helper("gpu-1.local", "s-2"), "helper:gpu-1.local/s-2"),
            // A node id from before names had a rule.
            (main("rack 1/a:b", "p1"), "main:rack 1/a:b/p1"),
        ] {
            assert_eq!(holder.to_string(), text);
            assert_eq!(text.parse::<Holder>().unwrap(), holder);
            let (server, _) = text.rsplit_once('/').unwrap();
            assert_eq!(holder.server(), server);
        }
        for text in [
            "", "node-a/p1", "main:", "main:a", "main:/p1", "main:a/", "helper:a", "other:a/p1",
        ] {
            let error = text.parse::<Holder>().unwrap_err().to_string();
            assert!(
                error.starts_with(&format!("claim holder `{text}` is invalid: ")),
                "{error}"
            );
        }
    }
}
