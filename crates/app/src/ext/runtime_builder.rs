use tokio::runtime::Builder;

pub(crate) trait RuntimeBuilderExt {
    /// On macOS, run every thread the runtime starts (workers and the
    /// blocking pool) at user-interactive QoS, as candle's rayon threads
    /// are; otherwise the scheduler may move them to efficiency cores.
    /// Elsewhere this changes nothing. Replaces any `on_thread_start`
    /// callback set before.
    fn user_interactive_qos(&mut self) -> &mut Self;
}

impl RuntimeBuilderExt for Builder {
    fn user_interactive_qos(&mut self) -> &mut Self {
        #[cfg(target_os = "macos")]
        self.on_thread_start(|| {
            // SAFETY: changes only the calling thread's QoS class and takes
            // no pointers.
            unsafe {
                libc::pthread_set_qos_class_self_np(
                    libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                    0,
                );
            }
        });
        self
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn current_thread_qos() -> u32 {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED as u32;
        let mut priority = 0;
        // SAFETY: both pointers are to live locals; `class` is read as a u32
        // so a value outside `qos_class_t` can't make an invalid enum.
        let result = unsafe {
            libc::pthread_get_qos_class_np(
                libc::pthread_self(),
                (&raw mut class).cast::<libc::qos_class_t>(),
                &raw mut priority,
            )
        };
        assert_eq!(result, 0, "pthread_get_qos_class_np failed");
        class
    }

    /// The QoS class of a worker thread and of a blocking-pool thread.
    fn thread_qos(builder: &mut Builder) -> std::io::Result<(u32, u32)> {
        let runtime = builder.worker_threads(2).build()?;
        runtime.block_on(async {
            let worker = tokio::spawn(async { current_thread_qos() }).await?;
            let blocking = tokio::task::spawn_blocking(current_thread_qos).await?;
            Ok((worker, blocking))
        })
    }

    const USER_INTERACTIVE: u32 = libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE as u32;

    #[test]
    fn runtime_threads_run_at_user_interactive_qos() {
        let qos = thread_qos(Builder::new_multi_thread().user_interactive_qos()).unwrap();
        assert_eq!(qos, (USER_INTERACTIVE, USER_INTERACTIVE));
    }

    #[test]
    fn runtime_threads_without_it_keep_their_default_qos() {
        let (worker, blocking) = thread_qos(&mut Builder::new_multi_thread()).unwrap();
        assert_ne!(worker, USER_INTERACTIVE);
        assert_ne!(blocking, USER_INTERACTIVE);
    }
}
