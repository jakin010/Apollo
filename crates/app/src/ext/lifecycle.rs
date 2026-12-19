use std::future::Future;

use apollo_engine::lifecycle::{Engine, Lifecycle, Phase};
use tokio::sync::mpsc;

#[cfg(unix)]
use crate::status::DrainOutcome;

pub(crate) trait LifecycleExt {
    /// A Ctrl-C or SIGTERM drains; one while draining (or later) stops at once.
    fn stop_on_signals(&self);

    /// Each signal on `signals`: the first drains (drained by hand or not), any
    /// later one stops at once.
    fn stop_on(&self, signals: mpsc::UnboundedReceiver<()>);

    /// `step`, unless a stop is asked for first: then it is dropped, and `None`.
    async fn unless_stopped<T>(&self, step: impl Future<Output = T>) -> Option<T>;

    /// End a start that a stop interrupted: hand back what recovery took
    /// (within the hand-back limit), unless a second signal says to stop at once.
    async fn stopped_starting(&self, engine: Option<&Engine>) -> anyhow::Result<()>;

    /// `apollo drain` (`drain`), or `apollo drain --undo`: take this instance out
    /// of rotation, or back in.
    #[cfg(unix)]
    fn drain_by_hand(&self, drain: bool) -> DrainOutcome;

    /// The HAProxy agent's line as it stands now: `up ready NN%` while ready,
    /// with NN its weight (1 to 100), otherwise `drain`.
    fn agent_line(&self) -> String;
}

impl LifecycleExt for Lifecycle {
    fn stop_on_signals(&self) {
        let (tx, rx) = mpsc::unbounded_channel();
        // Listening from here on, so no signal is lost while one is handled.
        match crate::daemon::Signals::listen() {
            Ok(mut signals) => {
                tokio::spawn(async move {
                    loop {
                        signals.recv().await;
                        if tx.send(()).is_err() {
                            return;
                        }
                    }
                });
            }
            Err(e) => tracing::warn!(
                error = %e,
                "can't listen for SIGTERM and Ctrl-C: they won't drain the server"
            ),
        }
        self.stop_on(rx);
    }

    fn stop_on(&self, mut signals: mpsc::UnboundedReceiver<()>) {
        let lc = self.clone();
        tokio::spawn(async move {
            while signals.recv().await.is_some() {
                if lc.drain() {
                    tracing::info!(
                        "shutdown signal received; draining (a second one stops at once)"
                    );
                } else {
                    tracing::warn!("another shutdown signal: stopping at once");
                    lc.force();
                }
            }
        });
    }

    async fn unless_stopped<T>(&self, step: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.reached(Phase::Draining) => None,
            done = step => Some(done),
        }
    }

    async fn stopped_starting(&self, engine: Option<&Engine>) -> anyhow::Result<()> {
        self.stopping();
        tracing::info!("stopped while starting");
        if let Some(engine) = engine {
            tokio::select! {
                _ = engine.hand_back() => {}
                () = self.until_forced() => {
                    tracing::warn!("stopping at once, without handing the tasks back");
                }
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    fn drain_by_hand(&self, drain: bool) -> DrainOutcome {
        let changed = self.set_drained(drain);
        if changed && drain {
            tracing::info!(
                "drained (apollo drain): unready with weight 0, and taking no work over; \
                 still serving what it is sent"
            );
        } else if changed {
            tracing::info!(ready = self.ready(), "undrained (apollo drain --undo)");
        }
        DrainOutcome {
            drained: self.drained(),
            changed,
            phase: self.phase().name().to_string(),
            ready: self.ready(),
        }
    }

    fn agent_line(&self) -> String {
        let ready = self.ready();
        if ready {
            format!("up ready {}%\n", self.load().weight(ready))
        } else {
            "drain\n".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use apollo_engine::{Database, LoadSnapshot, Step};

    use super::*;

    #[tokio::test]
    async fn signals_that_come_together_are_each_handled() {
        let lc = Lifecycle::new();
        lc.serving();
        let (signal, signals) = mpsc::unbounded_channel();
        // Both arrive before the loop has handled the first.
        signal.send(()).unwrap();
        signal.send(()).unwrap();
        lc.stop_on(signals);
        tokio::time::timeout(Duration::from_secs(1), lc.until_forced())
            .await
            .expect("the second one stops at once");
        assert_eq!(lc.phase(), Phase::Stopping);
    }

    #[test]
    fn the_line_follows_the_lifecycle() {
        let lc = Lifecycle::new();
        for step in [
            Step::OpeningDatabase,
            Step::ConfiguringAuth,
            Step::LoadingBlocklists,
            Step::RecoveringTasks,
            Step::LoadingModels,
        ] {
            lc.starting(step);
            assert_eq!(lc.agent_line(), "drain\n", "{step:?}");
        }
        lc.serving();
        // No sample yet: idle.
        assert_eq!(lc.agent_line(), "up ready 100%\n");
        let busy = LoadSnapshot {
            utilization: 0.42,
            ..LoadSnapshot::default()
        };
        lc.publish_load(busy.clone());
        assert_eq!(lc.agent_line(), "up ready 60%\n");
        // Full, it keeps the lowest weight; it is never 0% while ready.
        lc.publish_load(LoadSnapshot {
            utilization: 1.0,
            ..LoadSnapshot::default()
        });
        assert_eq!(lc.agent_line(), "up ready 1%\n");
        // Out of touch with a shared database: weight 1.
        lc.publish_load(LoadSnapshot {
            database: Database::Stale {
                last_contact: Instant::now(),
            },
            ..busy.clone()
        });
        assert_eq!(lc.agent_line(), "up ready 1%\n");
        // Drained by hand, and back.
        lc.publish_load(busy);
        assert!(lc.set_drained(true));
        assert_eq!(lc.agent_line(), "drain\n");
        assert!(lc.set_drained(false));
        assert_eq!(lc.agent_line(), "up ready 60%\n");
        assert!(lc.drain());
        assert_eq!(lc.agent_line(), "drain\n");
        lc.stopping();
        assert_eq!(lc.agent_line(), "drain\n");
    }
}
