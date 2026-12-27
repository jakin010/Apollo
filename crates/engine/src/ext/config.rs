use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use apollo_config::{AuthConfig, Config, ModelConfig};
use apollo_domain::model::DeviceSpec;
use apollo_inference::DeviceKind;

use super::ModelConfigExt;
use crate::EngineError;

pub(crate) trait ConfigExt: Sized {
    /// The database lists the config's enabled models match against, each with
    /// the category ids those models name.
    fn configured_lists(&self) -> BTreeMap<String, BTreeSet<u32>>;

    /// The config of model `label`, when it is defined and enabled.
    fn enabled_model(&self, label: &str) -> Result<&ModelConfig, EngineError>;

    /// `[app].idle_timeout` in milliseconds.
    fn idle_ms(&self) -> u64;

    /// `[app].device` resolved once, with its backend: `auto` to the device
    /// it opens, any other device as named, checked by opening it for the
    /// first enabled model, which inherits it. Nothing falls back: a device
    /// that can't open is a config error. With no enabled model a named
    /// device stays unchecked until a worker opens it.
    fn app_device(&self) -> Result<(DeviceSpec, DeviceKind), EngineError>;

    /// The base folder of the engine's local files (the upload dir and the
    /// path hash cache): `[app].cache_dir` when set, else the per-user cache
    /// folder, or the temp folder when there is none, joined with `apollo`.
    fn cache_base(&self) -> PathBuf;

    /// What to warn of when cached results of a judged subject can stay after
    /// its tasks are gone, where deleting the subject no longer finds them.
    /// `None` without a judge, with the cache off, or when they can't.
    fn cache_outlives_subjects(&self) -> Option<String>;

    /// `self` with every restart-only setting set back to its value in `running`,
    /// and the names of those that differed. Of `[judges]` that is which judges
    /// there are; a judge in both configs is the new one.
    fn keep_restart_only(self, running: &Self) -> (Self, Vec<String>);
}

impl ConfigExt for Config {
    fn configured_lists(&self) -> BTreeMap<String, BTreeSet<u32>> {
        let mut lists: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
        for model in self.models.values().filter(|m| m.enabled) {
            if let Some(list) = model.database_list() {
                lists.entry(list.to_string()).or_default().extend(
                    model
                        .categories
                        .keys()
                        .filter_map(|id| id.parse::<u32>().ok()),
                );
            }
        }
        lists
    }

    fn enabled_model(&self, label: &str) -> Result<&ModelConfig, EngineError> {
        let Some(model) = self.models.get(label) else {
            return Err(EngineError::UnknownModel(label.to_string()));
        };
        if !model.enabled {
            return Err(EngineError::Incompatible(format!(
                "model '{label}' is disabled"
            )));
        }
        Ok(model)
    }

    fn idle_ms(&self) -> u64 {
        u64::from(self.app.idle_timeout) * 1000
    }

    fn app_device(&self) -> Result<(DeviceSpec, DeviceKind), EngineError> {
        let configured = self.app.device;
        let first_enabled = self.models.iter().find(|(_, model)| model.enabled);
        let model = match (first_enabled, configured) {
            (Some((label, _)), _) => label.as_str(),
            // `auto` always opens; the name only labels its warnings.
            (None, DeviceSpec::Auto) => "",
            (None, DeviceSpec::Cpu) => return Ok((configured, DeviceKind::Cpu)),
            (None, DeviceSpec::Metal(_)) => return Ok((configured, DeviceKind::Metal)),
            (None, DeviceSpec::Cuda(_)) => return Ok((configured, DeviceKind::Cuda)),
        };
        let opened = apollo_inference::open_device(model, configured)
            .map_err(|error| EngineError::Config(error.to_string()))?;
        let kind = DeviceKind::from(&opened);
        // `auto` tries ordinal 0 of each backend.
        let resolved = match (configured, kind) {
            (DeviceSpec::Auto, DeviceKind::Cpu) => DeviceSpec::Cpu,
            (DeviceSpec::Auto, DeviceKind::Metal) => DeviceSpec::Metal(0),
            (DeviceSpec::Auto, DeviceKind::Cuda) => DeviceSpec::Cuda(0),
            (named, _) => named,
        };
        Ok((resolved, kind))
    }

    fn cache_base(&self) -> PathBuf {
        match &self.app.cache_dir {
            Some(dir) => PathBuf::from(dir),
            None => dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("apollo"),
        }
    }

    fn cache_outlives_subjects(&self) -> Option<String> {
        let cache = self.cache.as_ref().filter(|cache| cache.enabled)?;
        if self.judges.is_empty() {
            return None;
        }
        let Some(ttl) = cache.ttl_secs else {
            return Some(
                "`[cache].ttl_secs` is unset: cached results of a judged subject stay after its \
                 tasks are deleted or expire"
                    .to_string(),
            );
        };
        let retention = self.database.retention.as_deref()?;
        let window: apollo_config::Duration = retention.parse().ok()?;
        (ttl > window.as_secs()).then(|| {
            format!(
                "`[cache].ttl_secs` ({ttl} s) is longer than `[database].retention` \
                 ({retention}): cached results of a judged subject outlive its tasks"
            )
        })
    }

    fn keep_restart_only(mut self, running: &Self) -> (Self, Vec<String>) {
        let mut changed = Vec::new();
        macro_rules! keep {
            ($($field:ident).+, $name:expr) => {
                if self.$($field).+ != running.$($field).+ {
                    changed.push($name.to_string());
                    self.$($field).+ = running.$($field).+.clone();
                }
            };
        }
        keep!(app.endpoint, "app.endpoint");
        keep!(app.port, "app.port");
        keep!(app.device, "app.device");
        keep!(app.cache_dir, "app.cache_dir");
        keep!(app.max_concurrent, "app.max_concurrent");
        keep!(app.max_concurrent_bulk, "app.max_concurrent_bulk");
        keep!(app.node_id, "app.node_id");
        keep!(app.config_file, "app.config_file");
        keep!(app.max_connection_age_secs, "app.max_connection_age_secs");
        keep!(
            app.max_connection_age_grace_secs,
            "app.max_connection_age_grace_secs"
        );
        keep!(inference.cpu_threads, "inference.cpu_threads");
        keep!(limits.max_request_bytes, "limits.max_request_bytes");
        keep!(
            privacy.subject_key_secret_file,
            "privacy.subject_key_secret_file"
        );
        keep!(tls, "tls");
        // `[auth.scopes]` applies on reload; the rest of `[auth]` waits.
        let auth = AuthConfig {
            scopes: self.auth.scopes.clone(),
            ..running.auth.clone()
        };
        if self.auth != auth {
            changed.push("auth".to_string());
            self.auth = auth;
        }
        keep!(database.backend, "database.backend");
        keep!(database.lease_secs, "database.lease_secs");
        keep!(database.sqlite, "database.sqlite");
        keep!(database.surrealdb, "database.surrealdb");
        keep!(database.postgres, "database.postgres");
        keep!(metrics.enabled, "metrics.enabled");
        keep!(metrics.endpoint, "metrics.endpoint");
        keep!(metrics.port, "metrics.port");
        keep!(health.enabled, "health.enabled");
        keep!(health.endpoint, "health.endpoint");
        keep!(health.port, "health.port");
        keep!(health.allow, "health.allow");
        keep!(health.agent_port, "health.agent_port");
        let added = self
            .judges
            .keys()
            .filter(|name| !running.judges.contains_key(*name));
        let removed = running
            .judges
            .keys()
            .filter(|name| !self.judges.contains_key(*name));
        let waiting: BTreeSet<String> = added.chain(removed).cloned().collect();
        for name in waiting {
            changed.push(format!("judges.{name}"));
            match running.judges.get(&name) {
                Some(judge) => self.judges.insert(name, judge.clone()),
                None => self.judges.remove(&name),
            };
        }
        (self, changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_base_is_the_cache_dir_when_set_and_the_user_cache_folder_otherwise() {
        let set: Config = "[app]\ncache_dir = \"/srv/apollo-cache\"\n"
            .parse::<Config>()
            .unwrap();
        assert_eq!(set.cache_base(), PathBuf::from("/srv/apollo-cache"));
        let unset: Config = "".parse::<Config>().unwrap();
        let platform = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("apollo");
        assert_eq!(unset.cache_base(), platform);
    }

    #[test]
    fn restart_only_settings_keep_their_running_values() {
        let running: Config = "[app]\nport = 8080\n".parse::<Config>().unwrap();
        let mut new = running.clone();
        new.app.port = 9090;
        new.app.max_retries = running.app.max_retries + 1;
        new.app.max_concurrent = 99;
        let (applied, changed) = new.keep_restart_only(&running);
        assert_eq!(changed, ["app.port", "app.max_concurrent"]);
        assert_eq!(applied.app.port, 8080);
        assert_eq!(applied.app.max_concurrent, running.app.max_concurrent);
        // Live settings are applied.
        assert_eq!(applied.app.max_retries, running.app.max_retries + 1);
    }

    #[test]
    fn the_bulk_cap_waits_for_a_restart_and_the_bulk_limit_applies() {
        let unset = "".parse::<Config>().unwrap();
        let [four, five] = [4, 5].map(|cap| {
            format!("[app]\nmax_concurrent_bulk = {cap}\nmax_pending_bulk = {cap}\n")
                .parse::<Config>()
                .unwrap()
        });
        for (new, running) in [(&five, &four), (&four, &unset), (&unset, &four)] {
            let (applied, changed) = new.clone().keep_restart_only(running);
            assert_eq!(changed, ["app.max_concurrent_bulk"]);
            assert_eq!(
                applied.app.max_concurrent_bulk,
                running.app.max_concurrent_bulk
            );
            assert_eq!(applied.app.max_pending_bulk, new.app.max_pending_bulk);
        }
    }

    #[test]
    fn the_longest_wait_applies_on_reload() {
        let running = "".parse::<Config>().unwrap();
        let new = "[app]\nmax_wait = \"26h\"\n".parse::<Config>().unwrap();
        let (applied, changed) = new.keep_restart_only(&running);
        assert_eq!(changed, Vec::<String>::new());
        assert_eq!(applied.app.max_wait, "26h");
    }

    #[test]
    fn auth_scopes_apply_on_reload_and_the_rest_of_auth_waits() {
        let running: Config = "[auth]\npublic_key = \"k4.public.a\"\n\
                               [auth.scopes]\nblocklist = [\"lists\"]\n"
            .parse::<Config>()
            .unwrap();
        let mut scopes = running.clone();
        scopes.auth.scopes.blocklist = vec!["ops".into()];
        scopes.auth.scopes.admin = vec!["ops".into()];
        scopes.auth.scopes.calibrator = vec!["tuner".into()];
        let (applied, changed) = scopes.clone().keep_restart_only(&running);
        assert!(changed.is_empty(), "{changed:?}");
        assert_eq!(applied.auth, scopes.auth);

        // Another `[auth]` key is kept and reported, as today; the scopes
        // beside it still apply.
        let mut both = scopes.clone();
        both.auth.public_key = Some("k4.public.b".into());
        both.auth.enabled = false;
        let (applied, changed) = both.keep_restart_only(&running);
        assert_eq!(changed, ["auth"]);
        assert_eq!(applied.auth.public_key, running.auth.public_key);
        assert!(applied.auth.enabled);
        assert_eq!(applied.auth.scopes, scopes.auth.scopes);
    }

    #[test]
    fn app_device_waits_for_a_restart() {
        let running: Config = "".parse::<Config>().unwrap();
        let mut new = running.clone();
        new.app.device = DeviceSpec::Metal(1);
        let (applied, changed) = new.keep_restart_only(&running);
        assert_eq!(changed, ["app.device"]);
        assert_eq!(applied.app.device, DeviceSpec::Auto);
    }

    #[test]
    fn the_cpu_threads_and_the_request_size_wait_for_a_restart_with_the_app_device() {
        let running: Config =
            "[inference]\ncpu_threads = 4\n[limits]\nmax_request_bytes = \"8mb\"\n"
                .parse::<Config>()
                .unwrap();
        let mut new = running.clone();
        new.app.device = DeviceSpec::Cpu;
        new.inference.cpu_threads = Some(8);
        new.limits.max_request_bytes = "16mb".into();
        new.limits.max_text = "1mb".into();
        let (applied, changed) = new.keep_restart_only(&running);
        assert_eq!(
            changed,
            [
                "app.device",
                "inference.cpu_threads",
                "limits.max_request_bytes"
            ]
        );
        assert_eq!(applied.app.device, running.app.device);
        assert_eq!(applied.inference.cpu_threads, Some(4));
        assert_eq!(applied.limits.max_request_bytes, "8mb");
        // The other limits apply.
        assert_eq!(applied.limits.max_text, "1mb");
    }

    #[test]
    fn setting_or_unsetting_cpu_threads_waits_for_a_restart() {
        let unset: Config = "".parse::<Config>().unwrap();
        let mut set = unset.clone();
        set.inference.cpu_threads = Some(2);
        let (applied, changed) = set.clone().keep_restart_only(&unset);
        assert_eq!(
            (changed, applied.inference.cpu_threads),
            (vec!["inference.cpu_threads".to_string()], None)
        );
        let (applied, changed) = unset.keep_restart_only(&set);
        assert_eq!(
            (changed, applied.inference.cpu_threads),
            (vec!["inference.cpu_threads".to_string()], Some(2))
        );
    }

    #[test]
    fn the_subject_secret_file_waits_for_a_restart() {
        let unset = "".parse::<Config>().unwrap();
        let [one, two] = ["one", "two"].map(|file| {
            format!("[privacy]\nsubject_key_secret_file = \"{file}\"\n")
                .parse::<Config>()
                .unwrap()
        });
        for (new, running) in [(&two, &one), (&one, &unset), (&unset, &one)] {
            let (applied, changed) = new.clone().keep_restart_only(running);
            assert_eq!(changed, ["privacy.subject_key_secret_file"]);
            assert_eq!(applied.privacy, running.privacy);
        }
        let (_, changed) = one.clone().keep_restart_only(&one);
        assert!(changed.is_empty(), "{changed:?}");
    }

    /// Judges `(name, max_queued)`, the policy text differing with it.
    fn with_judges(judges: &[(&str, u32)]) -> Config {
        let toml: String = judges
            .iter()
            .map(|(name, max)| {
                format!("[judges.{name}]\npolicy = \"p.toml\"\nmax_queued = {max}\n")
            })
            .collect();
        let mut config = toml.parse::<Config>().unwrap();
        for judge in config.judges.values_mut() {
            judge.set_policy_text(format!("policy {}", judge.max_queued));
        }
        config
    }

    #[test]
    fn a_judge_is_added_or_removed_at_a_restart_and_a_kept_one_changes_at_once() {
        let running = with_judges(&[("b", 1), ("d", 1)]);
        for (new, applied, names) in [
            (vec![("b", 2), ("d", 1)], vec![("b", 2), ("d", 1)], vec![]),
            (
                vec![("a", 1), ("b", 2), ("e", 1)],
                vec![("b", 2), ("d", 1)],
                vec!["judges.a", "judges.d", "judges.e"],
            ),
            (
                vec![],
                vec![("b", 1), ("d", 1)],
                vec!["judges.b", "judges.d"],
            ),
        ] {
            let (config, changed) = with_judges(&new).keep_restart_only(&running);
            assert_eq!(changed, names, "{new:?}");
            assert_eq!(config.judges, with_judges(&applied).judges, "{new:?}");
        }
        let (config, changed) = running.keep_restart_only(&with_judges(&[]));
        assert_eq!(changed, ["judges.b", "judges.d"]);
        assert!(config.judges.is_empty());
    }

    #[test]
    fn cached_results_that_can_outlive_a_subject_s_tasks_are_warned_of() {
        const UNSET: &str = "`[cache].ttl_secs` is unset: cached results of a judged subject \
                             stay after its tasks are deleted or expire";
        const LONGER: &str = "`[cache].ttl_secs` (86400 s) is longer than `[database].retention` \
                              (1h): cached results of a judged subject outlive its tasks";
        const JUDGE: &str = "[judges.profiles]\npolicy = \"profiles.toml\"\n";
        const HOUR: &str = "[database]\nretention = \"1h\"\n";
        for (cache, database, warning) in [
            ("[cache]\n", "", Some(UNSET)),
            ("[cache]\n", HOUR, Some(UNSET)),
            ("[cache]\nttl_secs = 86400\n", HOUR, Some(LONGER)),
            ("[cache]\nttl_secs = 3600\n", HOUR, None),
            ("[cache]\nttl_secs = 60\n", HOUR, None),
            ("[cache]\nttl_secs = 86400\n", "", None),
            ("[cache]\nenabled = false\n", HOUR, None),
            ("", HOUR, None),
        ] {
            let judged = format!("{cache}{database}{JUDGE}")
                .parse::<Config>()
                .unwrap();
            let given = judged.cache_outlives_subjects();
            assert_eq!(given.as_deref(), warning, "{cache}{database}");
            let plain = format!("{cache}{database}").parse::<Config>().unwrap();
            assert_eq!(plain.cache_outlives_subjects(), None, "{cache}{database}");
        }
    }

    fn with_app_device(device: &str, models: &str) -> Config {
        format!("[app]\ndevice = \"{device}\"\n{models}")
            .parse::<Config>()
            .unwrap()
    }

    const NSFW: &str = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"a/b\"\n";

    #[test]
    fn app_device_resolves_auto_to_the_device_it_opens() {
        for models in ["", NSFW] {
            let (device, kind) = with_app_device("auto", models).app_device().unwrap();
            let expected = match kind {
                DeviceKind::Cpu => DeviceSpec::Cpu,
                DeviceKind::Metal => DeviceSpec::Metal(0),
                DeviceKind::Cuda => DeviceSpec::Cuda(0),
            };
            assert_eq!(device, expected, "{models}");
        }
    }

    #[test]
    fn app_device_cpu_resolves_to_the_cpu() {
        for models in ["", NSFW] {
            let resolved = with_app_device("cpu", models).app_device().unwrap();
            assert_eq!(resolved, (DeviceSpec::Cpu, DeviceKind::Cpu), "{models}");
        }
    }

    #[test]
    fn an_app_device_that_cannot_open_is_a_config_error_naming_it_and_never_falls_back() {
        let error = with_app_device("metal:64", NSFW).app_device().unwrap_err();
        let EngineError::Config(message) = &error else {
            panic!("expected a config error, got {error}");
        };
        assert!(
            message.starts_with("model `nsfw`: device `metal:64` from `[app].device` "),
            "{message}"
        );
    }

    #[test]
    fn a_named_app_device_no_enabled_model_uses_is_not_opened() {
        let disabled = format!("{NSFW}enabled = false\n");
        for models in ["", disabled.as_str()] {
            let resolved = with_app_device("metal:64", models).app_device().unwrap();
            assert_eq!(
                resolved,
                (DeviceSpec::Metal(64), DeviceKind::Metal),
                "{models}"
            );
        }
    }

    #[test]
    fn the_connection_age_waits_for_a_restart() {
        let running: Config = "".parse::<Config>().unwrap();
        let mut new = running.clone();
        new.app.max_connection_age_secs = 600;
        new.app.max_connection_age_grace_secs = 900;
        let (applied, changed) = new.keep_restart_only(&running);
        assert_eq!(
            changed,
            [
                "app.max_connection_age_secs",
                "app.max_connection_age_grace_secs"
            ]
        );
        assert_eq!(
            (
                applied.app.max_connection_age_secs,
                applied.app.max_connection_age_grace_secs
            ),
            (0, 300)
        );
    }

    #[test]
    fn metrics_allow_applies_on_reload_and_the_listener_settings_wait() {
        let running: Config = "[metrics]\nenabled = true\n".parse::<Config>().unwrap();
        let mut new = running.clone();
        new.metrics.allow = Some(vec!["10.0.0.0/8".into()]);
        new.metrics.port = 9500;
        new.metrics.enabled = false;
        let (applied, changed) = new.keep_restart_only(&running);
        assert_eq!(changed, ["metrics.enabled", "metrics.port"]);
        assert_eq!(applied.metrics.allow, Some(vec!["10.0.0.0/8".to_string()]));
        assert_eq!(applied.metrics.port, running.metrics.port);
        assert!(applied.metrics.enabled);
    }

    #[test]
    fn the_health_listener_waits_for_a_restart_and_the_drain_and_load_settings_apply() {
        let running: Config = "[health]\nenabled = true\n".parse::<Config>().unwrap();
        let mut new = running.clone();
        new.health.enabled = false;
        new.health.endpoint = Some("10.0.0.5".into());
        new.health.port = 9500;
        new.health.allow = Some(vec!["10.0.0.0/8".into()]);
        new.health.agent_port = 9466;
        new.health.degraded_at = 0.8;
        new.app.drain_delay_secs = 5;
        new.app.drain_timeout_secs = 0;
        let (applied, changed) = new.keep_restart_only(&running);
        assert_eq!(
            changed,
            [
                "health.enabled", "health.endpoint", "health.port", "health.allow",
                "health.agent_port"
            ]
        );
        assert_eq!(
            (
                &applied.health.endpoint,
                applied.health.port,
                &applied.health.allow,
                applied.health.agent_port
            ),
            (&running.health.endpoint, running.health.port, &None, 0)
        );
        assert!(applied.health.enabled);
        // These apply.
        assert_eq!(applied.health.degraded_at, 0.8);
        assert_eq!(
            (applied.app.drain_delay_secs, applied.app.drain_timeout_secs),
            (5, 0)
        );
    }

    #[test]
    fn only_enabled_database_models_name_lists() {
        let config = r#"
            [models.a]
            architecture = "pdq"
            hash_source = "database"
            list = "known"
            categories = { 1 = "x", 2 = "y" }
            [models.b]
            architecture = "pdq"
            hash_source = "database"
            list = "other"
            categories = { 3 = "z" }
            enabled = false
            [models.c]
            architecture = "vit"
            repo = "r"
            "#
        .parse::<Config>()
        .unwrap();
        assert_eq!(
            config.configured_lists(),
            BTreeMap::from([("known".to_string(), BTreeSet::from([1, 2]))])
        );
    }
}
