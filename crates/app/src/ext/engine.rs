use std::time::Duration;

use apollo_engine::lifecycle::{Engine, Phase};
use tokio::task::JoinHandle;

pub(crate) trait EngineExt {
    /// Stop serving `[app].drain_delay_secs` after the drain begins (as the
    /// config says then), or at once when forced.
    fn stop_after_drain_delay(&self);

    /// Serving, once every pinned model has tried its first load (loaded or
    /// not), unless a stop comes first.
    fn ready_after_preloads(&self);

    /// Once the stop begins, the drain of the runs beside the server's drain
    /// of the open calls: the tasks not started yet go back at once (on a
    /// shared database), and the runs get `[app].drain_timeout_secs` (as
    /// the config says then; `0`: no limit) to end, unless a forced stop
    /// cuts it short. Whether every run ended.
    fn drain_runs_at_stop(&self) -> JoinHandle<bool>;
}

impl EngineExt for Engine {
    fn stop_after_drain_delay(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let lc = engine.lifecycle().clone();
            lc.reached(Phase::Draining).await;
            let delay = Duration::from_secs(engine.config().app.drain_delay_secs.into());
            if !delay.is_zero() {
                tracing::info!(
                    ?delay,
                    "unready, and still serving while load balancers stop sending work here"
                );
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = lc.until_forced() => {}
                }
            }
            lc.stopping();
        });
    }

    fn ready_after_preloads(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let lc = engine.lifecycle().clone();
            tokio::select! {
                () = engine.preloads_attempted() => {}
                () = lc.reached(Phase::Draining) => return,
            }
            lc.serving();
            if lc.ready() {
                tracing::info!("apollo ready");
            } else if lc.drained() && lc.phase() == Phase::Serving {
                tracing::info!("apollo serving, but drained: `apollo drain --undo` makes it ready");
            }
        });
    }

    fn drain_runs_at_stop(&self) -> JoinHandle<bool> {
        let engine = self.clone();
        tokio::spawn(async move {
            engine.lifecycle().reached(Phase::Stopping).await;
            let wait = match engine.config().app.drain_timeout_secs {
                0 => None,
                secs => Some(Duration::from_secs(secs.into())),
            };
            let ended = engine.drain(wait).await;
            if !ended {
                tracing::warn!("stopping with tasks still running: they are handed back");
            }
            ended
        })
    }
}
