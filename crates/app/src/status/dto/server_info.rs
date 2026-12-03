use std::time::SystemTime;

/// Static facts about this server, reported by `apollo status`.
#[derive(Clone)]
pub(crate) struct ServerInfo {
    pub started_at: SystemTime,
    pub listen: String,
    pub tls: bool,
    pub mutual_tls: bool,
    pub auth: bool,
    pub config_file: Option<String>,
    pub database: String,
    pub log_file: Option<String>,
}
