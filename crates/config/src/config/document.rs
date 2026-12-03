//! Format-preserving edits of a TOML file. Backs the `config` CLI subcommand.

use std::fmt::{self, Write as _};
use std::path::Path;
use std::str::FromStr;

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use crate::error::ConfigError;

/// A config or taxonomy file whose comments and layout survive edits. Values
/// are read and changed by dotted key (e.g. `models.nsfw.repo`).
#[derive(Debug, Clone)]
pub struct ConfigDocument(DocumentMut);

impl ConfigDocument {
    /// Load a config file as an editable, format-preserving document.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text =
            std::fs::read_to_string(path).map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
        text.parse()
    }

    /// Write the document back to disk.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        std::fs::write(path, self.to_string()).map_err(|e| ConfigError::Io(path.to_path_buf(), e))
    }

    /// Create a default config (only `[app]`, with defaults) if the file does not
    /// exist. Returns `true` if it was created.
    pub fn create_default_if_missing(path: &Path) -> Result<bool, ConfigError> {
        if path.exists() {
            return Ok(false);
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| ConfigError::Io(parent.to_path_buf(), e))?;
        }
        std::fs::write(path, Self::default_text())
            .map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
        Ok(true)
    }

    fn default_text() -> String {
        let app = crate::AppConfig::default();
        let mut s = String::new();
        s.push_str("[app]\n");
        // Writing to a String cannot fail.
        let _ = writeln!(s, "endpoint       = \"{}\"", app.endpoint);
        let _ = writeln!(s, "port           = {}", app.port);
        let _ = writeln!(s, "max_concurrent = {}", app.max_concurrent);
        let _ = writeln!(s, "idle_timeout   = {}", app.idle_timeout);
        let _ = writeln!(s, "log_level      = \"{}\"", app.log_level);
        s
    }

    /// Get the value at a dotted key (e.g. `models.nsfw.repo`) as TOML text.
    pub fn get(&self, key: &str) -> Option<String> {
        let mut segs = key.split('.');
        let first = segs.next()?;
        let mut item = self.0.as_table().get(first)?;
        for seg in segs {
            item = item.get(seg)?;
        }
        Some(Self::render_item(item))
    }

    /// Set the value at a dotted key, creating intermediate tables as needed.
    /// Keys may lead through inline tables (`trigger = { threshold = 0.85 }`).
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        self.set_value(key, Self::parse_value(value))
    }

    /// [`Self::set`] with a value already typed (e.g. a float that must stay a float).
    pub fn set_value(&mut self, key: &str, value: Value) -> Result<(), ConfigError> {
        let segs: Vec<&str> = key.split('.').collect();
        let (last, parents) = segs
            .split_last()
            .ok_or_else(|| ConfigError::EditOp("empty key".into()))?;

        let mut table: &mut dyn TableLike = self.0.as_table_mut();
        for &seg in parents {
            if table.get(seg).is_none() {
                table.insert(seg, Item::Table(Table::new()));
            }
            table = table
                .get_mut(seg)
                .and_then(Item::as_table_like_mut)
                .ok_or_else(|| ConfigError::EditOp(format!("'{seg}' is not a table")))?;
        }
        match table.get_mut(last) {
            // Keep the existing value's comments and spacing.
            Some(Item::Value(old)) => {
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            _ => {
                table.insert(last, Item::Value(value));
            }
        }
        Ok(())
    }

    /// Remove the value at a dotted key. Returns `true` if something was removed.
    pub fn remove(&mut self, key: &str) -> Result<bool, ConfigError> {
        let segs: Vec<&str> = key.split('.').collect();
        let (last, parents) = segs
            .split_last()
            .ok_or_else(|| ConfigError::EditOp("empty key".into()))?;

        let mut table: &mut dyn TableLike = self.0.as_table_mut();
        for &seg in parents {
            match table.get_mut(seg).and_then(Item::as_table_like_mut) {
                Some(t) => table = t,
                None => return Ok(false),
            }
        }
        Ok(table.remove(last).is_some())
    }

    /// Remove every category's `threshold` from a taxonomy file.
    pub fn remove_thresholds(&mut self) {
        for (_, parent) in self.0.as_table_mut().iter_mut() {
            if let Some(parent) = parent.as_table_like_mut() {
                for (_, child) in parent.iter_mut() {
                    if let Some(child) = child.as_table_like_mut() {
                        child.remove("threshold");
                    }
                }
            }
        }
    }

    /// Render an item: as the TOML text a file would hold.
    fn render_item(item: &Item) -> String {
        match item.as_value() {
            Some(v) => v.to_string().trim().to_string(),
            None => item.to_string().trim().to_string(),
        }
    }

    /// Interpret a CLI string as a TOML scalar: bool, integer, float, else string.
    fn parse_value(s: &str) -> Value {
        if let Ok(b) = s.parse::<bool>() {
            Value::from(b)
        } else if let Ok(i) = s.parse::<i64>() {
            Value::from(i)
        } else if let Ok(f) = s.parse::<f64>() {
            Value::from(f)
        } else {
            Value::from(s)
        }
    }
}

impl FromStr for ConfigDocument {
    type Err = ConfigError;

    fn from_str(text: &str) -> Result<Self, ConfigError> {
        text.parse::<DocumentMut>()
            .map(Self)
            .map_err(|e| ConfigError::Edit(ConfigError::at(e.message(), text, e.span())))
    }
}

impl fmt::Display for ConfigDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::ConfigDocument;

    #[test]
    fn set_get_remove_roundtrip() {
        let mut doc: ConfigDocument = "[app]\nport = 8080\n".parse().unwrap();

        doc.set("app.port", "9090").unwrap();
        assert_eq!(doc.get("app.port").as_deref(), Some("9090"));

        doc.set("models.nsfw.repo", "Falconsai/nsfw_image_detection")
            .unwrap();
        assert_eq!(
            doc.get("models.nsfw.repo").as_deref(),
            Some("\"Falconsai/nsfw_image_detection\"")
        );

        assert!(doc.remove("app.port").unwrap());
        assert!(doc.get("app.port").is_none());
    }

    #[test]
    fn remove_reaches_into_inline_tables() {
        let mut doc: ConfigDocument = "[m]\ntrigger = { labels = [1], threshold = 0.5 }\n"
            .parse()
            .unwrap();
        assert!(doc.remove("m.trigger.threshold").unwrap());
        assert!(!doc.remove("m.trigger.threshold").unwrap());
        assert_eq!(doc.get("m.trigger.labels").as_deref(), Some("[1]"));
    }

    #[test]
    fn get_shows_a_table_as_toml() {
        let doc: ConfigDocument = "[app]\nport = 1\n\n[[steps]]\na = 1\n".parse().unwrap();
        assert_eq!(doc.get("app").as_deref(), Some("port = 1"));
        let steps = doc.get("steps").unwrap();
        assert!(
            steps.contains("a = 1") && !steps.contains("ArrayOfTables"),
            "{steps}"
        );
    }

    #[test]
    fn set_reaches_into_inline_tables_and_keeps_comments() {
        let text = r#"
[models.nsfw]
repo = "a/b"
trigger = { labels = [1], threshold = 0.85 }

[models.general.trigger]
labels    = [3]
threshold = 0.5   # tuned by hand
"#;
        let mut doc: ConfigDocument = text.parse().unwrap();
        doc.set_value("models.nsfw.trigger.threshold", 0.7.into())
            .unwrap();
        doc.set_value("models.general.trigger.threshold", 0.65.into())
            .unwrap();
        let out = doc.to_string();
        assert!(
            out.contains("trigger = { labels = [1], threshold = 0.7 }"),
            "{out}"
        );
        assert!(out.contains("threshold = 0.65   # tuned by hand"), "{out}");
    }
}
