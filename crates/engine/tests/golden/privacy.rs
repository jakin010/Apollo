//! The check a fixture's key and text pass before they are written
//! (F-004/R-47): no home path, and not this machine's host or user names.

use std::process::Command;

/// What a fixture must not hold.
#[derive(Debug, Clone, Default)]
pub(crate) struct Privacy {
    home: Option<String>,
    host_names: Vec<String>,
    user_names: Vec<String>,
}

impl Privacy {
    /// `home`, and the names to look for: empty ones are dropped, and a host
    /// name with a domain (`box.local`) is also looked for without it.
    pub(crate) fn new(
        home: Option<String>, host_names: Vec<String>, user_names: Vec<String>,
    ) -> Self {
        let host_names = host_names
            .into_iter()
            .flat_map(|name| {
                let short = name
                    .trim()
                    .split_once('.')
                    .map(|(first, _)| first.to_string());
                [Some(name), short]
            })
            .flatten()
            .collect();
        let keep = |names: Vec<String>| {
            let mut names: Vec<String> = names
                .into_iter()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .collect();
            names.sort();
            names.dedup();
            names
        };
        Self {
            home: home.filter(|home| !home.trim().is_empty()),
            host_names: keep(host_names),
            user_names: keep(user_names),
        }
    }

    /// This machine's home path, host names and user names.
    pub(crate) fn current() -> Self {
        let home = dirs::home_dir().map(|home| home.to_string_lossy().into_owned());
        let host_names = [
            command(&["hostname"]),
            std::fs::read_to_string("/proc/sys/kernel/hostname").ok(),
            command(&["scutil", "--get", "ComputerName"]),
            command(&["scutil", "--get", "LocalHostName"]),
            std::env::var("HOSTNAME").ok(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut user_names: Vec<String> = [
            std::env::var("USER").ok(),
            std::env::var("LOGNAME").ok(),
            command(&["id", "-un"]),
        ]
        .into_iter()
        .flatten()
        .collect();
        if let Some(last) = dirs::home_dir()
            .as_deref()
            .and_then(std::path::Path::file_name)
        {
            user_names.push(last.to_string_lossy().into_owned());
        }
        Self::new(home, host_names, user_names)
    }

    /// Whether a host name was found: without one the check can't be
    /// trusted.
    pub(crate) fn knows_the_host(&self) -> bool {
        !self.host_names.is_empty()
    }

    /// `Err` naming the check that `text` (described as `what`) failed. The
    /// names themselves are not repeated.
    pub(crate) fn check(&self, what: &str, text: &str) -> Result<(), String> {
        for path in ["/Users/", "/home/"] {
            if text.contains(path) {
                return Err(format!("{what} holds `{path}`, the start of a home path"));
            }
        }
        if let Some(home) = &self.home
            && text.contains(home.as_str())
        {
            return Err(format!("{what} holds this machine's home path"));
        }
        let lower = text.to_lowercase();
        if self
            .host_names
            .iter()
            .any(|name| lower.contains(&name.to_lowercase()))
        {
            return Err(format!("{what} holds this machine's host name"));
        }
        if self
            .user_names
            .iter()
            .any(|name| lower.contains(&name.to_lowercase()))
        {
            return Err(format!("{what} holds this machine's user name"));
        }
        Ok(())
    }
}

/// The trimmed output of `program args`, when it ran and printed something.
fn command(argv: &[&str]) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let output = Command::new(program).args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn privacy() -> Privacy {
        Privacy::new(
            Some("/srv/people/someone".into()),
            vec!["Build-Box-7".into(), " ".into()],
            vec!["someone".into(), String::new()],
        )
    }

    #[test]
    fn model_class_facts_pass() {
        let text = r#"{"numerics": "metal-applegpu_g13s-macos25A354-msl3.2-fastmath",
            "family": "vit", "at": "label 1 (nsfw)"}"#;
        assert_eq!(privacy().check("the fixture", text), Ok(()));
    }

    #[test]
    fn a_home_path_prefix_fails_and_is_named() {
        for (text, named) in [
            ("weights at /Users/x/model", "`/Users/`"),
            ("weights at /home/x/model", "`/home/`"),
        ] {
            let error = Privacy::default().check("the fixture", text).unwrap_err();
            assert!(error.contains(named), "{error}");
            assert!(error.starts_with("the fixture"), "{error}");
        }
    }

    #[test]
    fn this_machine_s_home_path_fails() {
        let error = privacy()
            .check("the key", "x /srv/people/someone/cache")
            .unwrap_err();
        assert!(error.contains("home path"), "{error}");
    }

    #[test]
    fn the_host_name_fails_in_any_case_and_isn_t_repeated() {
        let error = privacy()
            .check("the fixture", "made on build-box-7")
            .unwrap_err();
        assert_eq!(error, "the fixture holds this machine's host name");
    }

    #[test]
    fn the_user_name_fails() {
        let error = privacy().check("the key", "cpu-SOMEONE").unwrap_err();
        assert_eq!(error, "the key holds this machine's user name");
    }

    #[test]
    fn empty_names_are_dropped_so_they_match_nothing() {
        let privacy = Privacy::new(Some("  ".into()), vec![String::new()], vec![" ".into()]);
        assert!(!privacy.knows_the_host());
        assert_eq!(privacy.check("the fixture", "anything at all"), Ok(()));
    }

    #[test]
    fn a_host_name_with_a_domain_is_also_checked_without_it() {
        let privacy = Privacy::new(None, vec!["build-box.local".into()], Vec::new());
        assert!(privacy.check("the fixture", "made on build-box").is_err());
        assert!(
            privacy
                .check("the fixture", "made on BUILD-BOX.LOCAL")
                .is_err()
        );
    }

    #[test]
    fn this_machine_s_own_names_are_found_and_refused() {
        let current = Privacy::current();
        assert!(current.knows_the_host(), "no host name found");
        let user = current.user_names.first().expect("no user name found");
        assert!(current.check("the fixture", user).is_err());
        let host = &current.host_names[0];
        assert!(current.check("the fixture", host).is_err());
    }
}
