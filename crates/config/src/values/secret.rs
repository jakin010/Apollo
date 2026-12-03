use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};

/// A password or key from the config. `Debug` hides it, and so does the error
/// for a value that isn't a string.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// The secret itself, for the one place that uses it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for Secret {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for Secret {
    fn from(text: &str) -> Self {
        Self(text.into())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // serde's own error quotes the value.
        String::deserialize(deserializer)
            .map(Self)
            .map_err(|_| serde::de::Error::custom("expected a string"))
    }
}

#[cfg(test)]
mod tests {
    use crate::Config;

    const WITH_SECRETS: &str = "[webhook]\nurl = \"http://h\"\nsecret = \"hunter2\"\n\
        [database.surrealdb]\nurl = \"u\"\nnamespace = \"n\"\ndatabase = \"d\"\npassword = \"hunter2\"\n\
        [database.postgres]\nhost = \"h\"\nuser = \"u\"\ndbname = \"d\"\npassword = \"hunter2\"\n";

    #[test]
    fn debug_output_of_a_config_hides_its_secrets() {
        let cfg: Config = WITH_SECRETS.parse().unwrap();
        let shown = format!("{cfg:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert_eq!(cfg.webhook.unwrap().secret.unwrap().expose(), "hunter2");
    }

    #[test]
    fn a_parse_error_never_quotes_a_secret() {
        for text in [
            WITH_SECRETS.replace("secret = \"hunter2\"", "secret = \"hunter2"),
            WITH_SECRETS.replace("secret = \"hunter2\"", "secret = [\"hunter2\"]"),
            WITH_SECRETS.replace("secret = \"hunter2\"", "secret = 1234567"),
        ] {
            let err = text.parse::<Config>().unwrap_err().to_string();
            assert!(
                !err.contains("hunter2") && !err.contains("1234567"),
                "{err}"
            );
            assert!(err.contains("line 3"), "{err}");
        }
    }
}
