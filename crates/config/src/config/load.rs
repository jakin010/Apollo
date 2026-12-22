//! Config discovery, parsing, and run-only overrides.
//!
//! Resolution order for *locating* the file: the `--config` flag, else the
//! built-in [`Config::default_path`]. `[app].config_file` records the canonical path
//! inside a loaded config (used for writes/reloads); it cannot locate the file
//! initially, since a file can't name the path used to find it.

use std::path::{Path, PathBuf};

use super::{Config, Overrides};
use crate::error::ConfigError;

impl Config {
    /// Built-in default config path: the per-user application config directory
    /// (`~/.config/apollo/config.toml` on Linux, `~/Library/Application
    /// Support/apollo/config.toml` on macOS, `%APPDATA%\apollo\config.toml` on
    /// Windows). Falls back to `./apollo/config.toml` when no home is known.
    /// Override with `--config`.
    pub fn default_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("apollo")
            .join("config.toml")
    }

    /// Read and parse a config from a specific file, with its judges' policy
    /// files. One that can't be read fails [`Config::validate`], not the load.
    pub fn load_from(path: &Path) -> Result<Self, ConfigError> {
        let text =
            std::fs::read_to_string(path).map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
        let mut config: Self = text.parse()?;
        if let Some(base) = path.parent() {
            config.resolve_paths(base);
        }
        for judge in config.judges.values_mut() {
            judge.read_policy();
        }
        Ok(config)
    }

    /// Resolve the config path (CLI flag wins, else the built-in default) and load it.
    pub fn load(cli_config: Option<&Path>) -> Result<Self, ConfigError> {
        let path = cli_config
            .map(Path::to_path_buf)
            .unwrap_or_else(Self::default_path);
        Self::load_from(&path)
    }

    /// Resolve relative file paths (model `path`, `taxonomy_file`, `hash_list` and `labels_file`, the `[tls]` files,
    /// `[auth].revocation_file`, `[privacy].subject_key_secret_file` and a judge's `policy`) against `base` (the directory of the config
    /// file), so downstream consumers can open them directly.
    fn resolve_paths(&mut self, base: &Path) {
        let resolve = |path: &mut String| {
            if Path::new(path.as_str()).is_relative() {
                *path = base.join(path.as_str()).to_string_lossy().into_owned();
            }
        };
        for model in self.models.values_mut() {
            if let Some(folder) = model.path.as_mut() {
                resolve(folder);
            }
            if let Some(tf) = model.taxonomy_file.as_mut() {
                resolve(tf);
            }
            if let Some(list) = model.hash_list.as_mut() {
                resolve(list);
            }
            if let Some(file) = model.labels_file.as_mut() {
                resolve(file);
            }
        }
        for judge in self.judges.values_mut() {
            resolve(&mut judge.policy);
        }
        if let Some(tls) = self.tls.as_mut() {
            resolve(&mut tls.cert_file);
            resolve(&mut tls.key_file);
            if let Some(ca) = tls.client_ca_file.as_mut() {
                resolve(ca);
            }
        }
        if let Some(file) = self.auth.revocation_file.as_mut() {
            resolve(file);
        }
        if let Some(file) = self.privacy.subject_key_secret_file.as_mut() {
            resolve(file);
        }
    }

    /// Apply run-only overrides in place.
    pub fn apply_overrides(&mut self, o: &Overrides) {
        if let Some(e) = &o.endpoint {
            self.app.endpoint = e.clone();
        }
        if let Some(p) = o.port {
            self.app.port = p;
        }
        if let Some(p) = o.health_port {
            self.health.port = p;
        }
        if let Some(p) = o.metrics_port {
            self.metrics.port = p;
        }
        if let Some(u) = &o.webhook_url {
            match self.webhook.as_mut() {
                // Also when the section turns delivery off: the flag asks for it.
                Some(w) => {
                    w.url = u.clone();
                    w.enabled = true;
                }
                // No [webhook] section: the flag alone enables delivery for this
                // run (unsigned, default redelivery interval).
                None => {
                    self.webhook = Some(crate::WebhookConfig {
                        enabled: true,
                        url: u.clone(),
                        secret: None,
                        redelivery_secs: crate::config::defaults::redelivery_secs(),
                    });
                }
            }
        }
    }
}
