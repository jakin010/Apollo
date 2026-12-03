use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, Weak};
use std::time::{Duration, Instant};

/// Sources a [`RefusalLog`] remembers, and distinct sources a summary counts.
pub(super) const MAX_SOURCES: usize = 256;
/// Lines a listener logs a minute, besides the summary.
pub(super) const MAX_LINES: usize = 10;
/// Peers a summary names.
pub(super) const LATEST: usize = 3;
const MINUTE: Duration = Duration::from_secs(60);

/// Which refusals a listener logs. A source's first refusal is logged, then
/// at most once a minute, and at most [`MAX_LINES`] lines a minute in all;
/// the rest go into a summary, logged once a minute. IPv6 sources are
/// grouped by /64.
pub(super) struct RefusalLog {
    listener: &'static str,
    local: SocketAddr,
    field: &'static str,
    /// When each source was last logged.
    pub(super) logged: HashMap<IpAddr, Instant>,
    /// When the current minute started, and the lines logged in it.
    minute: Instant,
    lines: usize,
    /// Refusals left out since the last summary, their sources (counted up
    /// to [`MAX_SOURCES`]) and the latest peers.
    skipped: u64,
    pub(super) skipped_sources: HashSet<IpAddr>,
    pub(super) latest: VecDeque<IpAddr>,
}

impl RefusalLog {
    pub(super) fn new(
        listener: &'static str, local: SocketAddr, field: &'static str, now: Instant,
    ) -> Self {
        Self {
            listener,
            local,
            field,
            logged: HashMap::new(),
            minute: now,
            lines: 0,
            skipped: 0,
            skipped_sources: HashSet::new(),
            latest: VecDeque::new(),
        }
    }

    /// A refusal of `peer` at `now`: the line to log, if it gets one.
    pub(super) fn refused(&mut self, peer: IpAddr, now: Instant) -> Option<String> {
        let peer = peer.to_canonical();
        let source = Self::source_of(peer);
        if now.saturating_duration_since(self.minute) >= MINUTE {
            self.minute = now;
            self.lines = 0;
        }
        let recent = self
            .logged
            .get(&source)
            .is_some_and(|at| now.saturating_duration_since(*at) < MINUTE);
        if !recent && self.lines < MAX_LINES && self.remember(source, now) {
            self.lines += 1;
            return Some(format!(
                "refused {peer} on the {} port {} (not in {})",
                self.listener, self.local, self.field
            ));
        }
        self.skipped += 1;
        if self.skipped_sources.len() < MAX_SOURCES {
            self.skipped_sources.insert(source);
        }
        self.latest.retain(|p| *p != peer);
        if self.latest.len() == LATEST {
            self.latest.pop_front();
        }
        self.latest.push_back(peer);
        None
    }

    /// Note that `source` was logged at `now`. False when the log is full of
    /// sources logged within the minute; then it isn't logged either.
    fn remember(&mut self, source: IpAddr, now: Instant) -> bool {
        if self.logged.len() >= MAX_SOURCES && !self.logged.contains_key(&source) {
            self.logged
                .retain(|_, at| now.saturating_duration_since(*at) < MINUTE);
            if self.logged.len() >= MAX_SOURCES {
                return false;
            }
        }
        self.logged.insert(source, now);
        true
    }

    /// The summary of the refusals left out since the last one, if any.
    pub(super) fn summary(&mut self) -> Option<String> {
        if self.skipped == 0 {
            return None;
        }
        let sources = match self.skipped_sources.len() {
            n if n >= MAX_SOURCES => format!("{n} or more sources"),
            1 => "1 source".to_string(),
            n => format!("{n} sources"),
        };
        let latest: Vec<String> = self.latest.iter().map(ToString::to_string).collect();
        let line = format!(
            "refused {} connection{} from {sources} on the {} port {} (not in {}); latest: {}",
            self.skipped,
            if self.skipped == 1 { "" } else { "s" },
            self.listener,
            self.local,
            self.field,
            latest.join(", ")
        );
        self.skipped = 0;
        self.skipped_sources.clear();
        self.latest.clear();
        Some(line)
    }

    /// Log `log`'s summary once a minute, until its guard is gone.
    pub(super) fn spawn_summaries(log: Weak<Mutex<Self>>) {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + MINUTE, MINUTE);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(log) = log.upgrade() else {
                    return;
                };
                let summary = log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .summary();
                if let Some(summary) = summary {
                    tracing::warn!("{summary}");
                }
            }
        });
    }

    /// The source a refusal is logged under: the address, or its /64 for IPv6.
    fn source_of(peer: IpAddr) -> IpAddr {
        match peer {
            IpAddr::V4(_) => peer,
            IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !u128::from(u64::MAX))),
        }
    }
}
