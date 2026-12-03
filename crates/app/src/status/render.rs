use std::time::SystemTime;

use apollo_domain::SystemTimeExt;

use super::{Rates, StatusReport};

impl StatusReport {
    /// Human-readable status, as printed by `apollo status`. With `rates` (watch
    /// mode) it adds live throughput.
    pub(crate) fn render(&self, now: SystemTime, rates: Option<&Rates>) -> String {
        let now_secs = now.unix_secs() as u64;
        let mut out = String::new();
        let mut line = |s: String| {
            out.push_str(&s);
            out.push('\n');
        };

        line(format!(
            "apollo {} — running (pid {}), up {}",
            self.version,
            self.pid,
            duration(now_secs.saturating_sub(self.started_at))
        ));
        let drained = if self.drained == Some(true) {
            ", drained (undo with apollo drain --undo)"
        } else {
            ""
        };
        match (&self.phase, &self.step) {
            (Some(phase), Some(step)) => line(format!("  phase      {phase} ({step}){drained}")),
            (Some(phase), None) => line(format!("  phase      {phase}{drained}")),
            _ => {}
        }
        let on = |b: bool| if b { "on" } else { "off" };
        line(format!(
            "  listening  {}   TLS {}{}, auth {}",
            self.listen,
            on(self.tls),
            if self.mutual_tls { " (mutual)" } else { "" },
            on(self.auth)
        ));
        line(format!("  device     {}", self.device));
        let generation = match (self.config_generation, self.config_loaded_at) {
            (Some(g), Some(at)) if g > 1 => format!(
                " (generation {g}, reloaded {} ago)",
                duration(now_secs.saturating_sub(at))
            ),
            _ => String::new(),
        };
        if let Some(c) = &self.config_file {
            line(format!("  config     {c}{generation}"));
        } else if !generation.is_empty() {
            line(format!("  config    {generation}"));
        }
        match self.load.as_ref().map(|l| l.database.as_str()) {
            Some(state @ ("ok" | "stale")) => {
                line(format!("  database   {} — contact {state}", self.database));
            }
            _ => line(format!("  database   {}", self.database)),
        }
        if let Some(l) = &self.log_file {
            line(format!("  log        {l}"));
        }
        line(format!(
            "  memory     {}{}",
            self.memory
                .used_bytes
                .map_or("unknown".into(), |b| format!("{} used", bytes(b))),
            self.memory
                .limit_bytes
                .map_or(String::new(), |l| format!(" (limit {})", bytes(l)))
        ));

        line(String::new());
        let q = &self.queue;
        let limit = if q.max_pending == 0 {
            "unlimited".to_string()
        } else {
            format!("limit {}", thousands(q.max_pending as u64))
        };
        line(format!(
            "queue      {} items in flight ({limit}); {} of {} slots busy, {} waiting",
            thousands(q.items_in_flight as u64),
            q.slots_busy,
            q.slots_total,
            q.slots_waiting
        ));
        if let Some(l) = &self.load {
            let degraded = if l.degraded.is_empty() {
                String::new()
            } else {
                format!("; degraded: {}", l.degraded.join(", "))
            };
            line(format!(
                "load       {:.0}% utilization, weight {}{degraded}",
                l.utilization * 100.0,
                l.weight
            ));
        }
        match &self.tasks {
            Some(t) => line(format!(
                "tasks      {} queued · {} processing · {} completed · {} failed · {} cancelled · {} deleted",
                thousands(t.queued),
                thousands(t.processing),
                thousands(t.completed),
                thousands(t.failed),
                thousands(t.cancelled),
                thousands(t.deleted)
            )),
            None => line(format!("tasks      {UNAVAILABLE}")),
        }
        if let Some(w) = &self.webhook {
            match w.pending {
                Some(n) => line(format!(
                    "webhook    {} — {} pending deliveries",
                    w.url,
                    thousands(n as u64)
                )),
                None => line(format!("webhook    {} — {UNAVAILABLE}", w.url)),
            }
        }
        for b in self.blocklists.iter().flatten() {
            let copy = match b.version {
                Some(v) => format!("version {v}, {} entries", thousands(b.entries as u64)),
                None => "not loaded".to_string(),
            };
            let stored = match b.stored_version {
                Some(v) if Some(v) == b.version => String::new(),
                Some(v) => format!("; database at version {v}"),
                None => "; database version unknown".to_string(),
            };
            let failures = match b.sync_failures {
                0 => String::new(),
                n => format!("; {} failed syncs", thousands(n)),
            };
            line(format!("blocklist  {} — {copy}{stored}{failures}", b.list));
        }
        if let Some(rates) = rates {
            let total: f64 = rates.values().sum();
            line(format!("throughput {} images/s", rate(total)));
        }

        line(String::new());
        line(format!("models ({})", self.models.len()));
        let rows: Vec<Vec<String>> = self
            .models
            .iter()
            .map(|m| {
                let state = if !m.enabled {
                    "disabled".to_string()
                } else if m.loaded {
                    if m.keep_in_memory {
                        "loaded (pinned)".to_string()
                    } else {
                        "loaded".to_string()
                    }
                } else {
                    "unloaded".to_string()
                };
                let mut row = vec![
                    m.label.clone(),
                    m.architecture.clone(),
                    m.repo.clone(),
                    state,
                    m.input_size.map_or("-".into(), |s| format!("{s}px")),
                    format!("{}/{}", m.queued_jobs, m.batch),
                    thousands(m.classified),
                ];
                if let Some(rates) = rates {
                    row.push(
                        rates
                            .get(&m.label)
                            .map_or("-".into(), |r| format!("{}/s", rate(*r))),
                    );
                }
                row.push(m.last_used.map_or("never".into(), |t| {
                    format!("{} ago", duration(now_secs.saturating_sub(t)))
                }));
                row
            })
            .collect();
        let mut header = vec![
            "LABEL", "ARCH", "REPO", "STATE", "INPUT", "QUEUE/BATCH", "CLASSIFIED",
        ];
        if rates.is_some() {
            header.push("RATE");
        }
        header.push("LAST USED");
        let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
        for row in &rows {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = (*w).max(cell.chars().count());
            }
        }
        let fmt_row = |cells: Vec<&str>| {
            let mut s = String::from("  ");
            for (i, (cell, w)) in cells.iter().zip(&widths).enumerate() {
                s.push_str(cell);
                if i + 1 < cells.len() {
                    s.push_str(&" ".repeat(w - cell.chars().count() + 2));
                }
            }
            s
        };
        line(fmt_row(header.clone()));
        for row in &rows {
            line(fmt_row(row.iter().map(String::as_str).collect()));
        }
        out
    }
}

/// What `apollo status` shows for counts the database did not answer in time.
const UNAVAILABLE: &str = "database unavailable";

/// Images per second: one decimal below 100, whole numbers above.
fn rate(r: f64) -> String {
    if r < 100.0 {
        format!("{r:.1}")
    } else {
        format!("{r:.0}")
    }
}

/// `1h 2m`, `3m 4s`, `5s`, `2d 3h`.
pub(super) fn duration(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    match (d, h, m) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{m}m {s}s"),
        (0, _, _) => format!("{h}h {m}m"),
        _ => format!("{d}d {h}h"),
    }
}

/// `512 B`, `1.5 KiB`, `1.2 GiB`.
pub(super) fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit + 1 < UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// `1234567` -> `1,234,567`.
pub(super) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
