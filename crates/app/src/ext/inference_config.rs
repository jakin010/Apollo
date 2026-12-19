use apollo_config::InferenceConfig;
use candle_core::utils::{get_num_threads, init_global_threadpool, num_threads_from_env};

/// Sizes candle's barrier pool; a set `cpu_threads` wins over it.
const CANDLE_NUM_THREADS: &str = "CANDLE_NUM_THREADS";

pub(crate) trait InferenceConfigExt {
    /// The CPU thread count: `cpu_threads`, else candle's own count
    /// (`RAYON_NUM_THREADS`, else one per core the process may use).
    fn cpu_thread_count(&self) -> usize;
    /// Build rayon's global pool (candle's CPU matmuls, tokenizers) with
    /// [`cpu_thread_count`](Self::cpu_thread_count) threads. Left alone,
    /// rayon starts one thread per logical CPU (hyperthreads, efficiency
    /// cores) while candle splits each matmul into one part per core, so the
    /// parts land on slower or shared CPUs. Must run before the process
    /// starts any other thread: it may change the environment, and the pool
    /// is built once, so a later call changes nothing.
    fn init_cpu_threads(&self);
    /// Log the thread count inference runs on.
    fn log_cpu_threads(&self);
}

impl InferenceConfigExt for InferenceConfig {
    fn cpu_thread_count(&self) -> usize {
        self.cpu_threads.unwrap_or_else(num_threads_from_env)
    }

    fn init_cpu_threads(&self) {
        if self.cpu_threads.is_some() && std::env::var_os(CANDLE_NUM_THREADS).is_some() {
            // SAFETY: called before the process starts any other thread (see
            // the trait), so nothing reads the environment at the same time.
            unsafe { std::env::remove_var(CANDLE_NUM_THREADS) };
        }
        init_global_threadpool(self.cpu_thread_count());
    }

    fn log_cpu_threads(&self) {
        let threads = get_num_threads();
        tracing::info!(threads, "CPU threads for inference");
        if let Some(wanted) = self.cpu_threads.filter(|&wanted| wanted != threads) {
            tracing::warn!(
                threads,
                "inference.cpu_threads = {wanted} was not applied: the thread pool already \
                 existed or could not start that many threads"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// Set in the child process: the `cpu_threads` it builds the pool with,
    /// or `unset`.
    const CHILD: &str = "APOLLO_TEST_CPU_THREADS_CHILD";
    /// Set in the child process: the count its pools must have, or
    /// `default` for candle's own count there.
    const EXPECTED: &str = "APOLLO_TEST_CPU_THREADS_EXPECTED";
    const CHILD_TEST: &str = "ext::inference_config::tests::child_builds_the_pool";

    /// Runs [`child_builds_the_pool`] in its own process, since the global
    /// pool is built once per process, with `env` set and the thread
    /// variables otherwise removed.
    fn run_child(cpu_threads: Option<usize>, expected: Option<usize>, env: &[(&str, &str)]) {
        let exe = std::env::current_exe().unwrap();
        let mut command = Command::new(exe);
        command
            .args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"])
            .env_remove("RAYON_NUM_THREADS")
            .env_remove(CANDLE_NUM_THREADS)
            .env(
                CHILD,
                cpu_threads.map_or("unset".to_string(), |n| n.to_string()),
            )
            .env(
                EXPECTED,
                expected.map_or("default".to_string(), |n| n.to_string()),
            )
            .envs(env.iter().copied());
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "the child run failed ({}):\n{stdout}{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "the child test did not run:\n{stdout}"
        );
    }

    /// Does nothing unless [`run_child`] started this process.
    #[test]
    fn child_builds_the_pool() {
        let Ok(cpu_threads) = std::env::var(CHILD) else {
            return;
        };
        let expected = match std::env::var(EXPECTED).unwrap().as_str() {
            "default" => num_threads_from_env(),
            n => n.parse().unwrap(),
        };
        let config = InferenceConfig {
            cpu_threads: (cpu_threads != "unset").then(|| cpu_threads.parse().unwrap()),
        };
        // A set count wins over CANDLE_NUM_THREADS; unset, it sizes the barrier pool.
        let barrier = match (config.cpu_threads, std::env::var(CANDLE_NUM_THREADS)) {
            (None, Ok(n)) => n.parse().unwrap(),
            _ => expected,
        };
        assert_eq!(config.cpu_thread_count(), expected);
        config.init_cpu_threads();
        assert_eq!(rayon::current_num_threads(), expected);
        assert_eq!(get_num_threads(), expected);
        assert_eq!(
            candle_core::utils::barrier_pool().n_workers(),
            barrier - 1,
            "the barrier pool runs on the calling thread and n - 1 workers"
        );
    }

    #[test]
    fn a_set_cpu_threads_sizes_the_rayon_pool_and_candles_count() {
        run_child(Some(3), Some(3), &[]);
    }

    #[test]
    fn a_set_cpu_threads_wins_over_rayon_num_threads_and_candle_num_threads() {
        run_child(
            Some(3),
            Some(3),
            &[("RAYON_NUM_THREADS", "5"), (CANDLE_NUM_THREADS, "7")],
        );
    }

    #[test]
    fn an_unset_cpu_threads_keeps_candles_own_count() {
        run_child(None, None, &[]);
    }

    #[test]
    fn an_unset_cpu_threads_honours_rayon_num_threads() {
        run_child(None, Some(5), &[("RAYON_NUM_THREADS", "5")]);
    }

    #[test]
    fn an_unset_cpu_threads_leaves_candle_num_threads_sizing_the_barrier_pool() {
        run_child(
            None,
            Some(5),
            &[("RAYON_NUM_THREADS", "5"), (CANDLE_NUM_THREADS, "7")],
        );
    }

    #[test]
    fn a_set_cpu_threads_of_1_gives_one_thread() {
        run_child(Some(1), Some(1), &[("RAYON_NUM_THREADS", "4")]);
    }
}
