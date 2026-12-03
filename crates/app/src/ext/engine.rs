use std::time::Duration;

use apollo_engine::{Engine, Phase};

pub(crate) trait EngineExt {
    /// Stop serving `[app].drain_delay_secs` after the drain begins (as the
    /// config says then), or at once when forced.
    fn stop_after_drain_delay(&self);

    /// Serving, once every pinned model has tried its first load (loaded or
    /// not), unless a stop comes first.
    fn ready_after_preloads(&self);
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
}
