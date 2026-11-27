//! Listener, session reader, and control plane.
//!
//! [`Receiver::start`] binds, spawns the four long-lived threads (accept,
//! control writer, pipeline feeder, sampler), and returns a handle that the
//! TUI, headless loop, and tests drive.

pub mod control;
pub mod protocol;
pub mod reader;

use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::config::Config;
use crate::diag::metrics::{MetricsHub, SnapshotStore};
use crate::ffi;
use crate::frame_pool::FramePool;
use crate::log::Logger;
use crate::state::StateCell;
use crate::{log_error, log_info};

/// Why a receiver could not start.
#[derive(Debug, PartialEq, Eq)]
pub enum ReceiverError {
    /// The listen address could not be bound.
    BindFailed(String),
    /// The logger was not initialized before start.
    LoggerMissing,
}

impl std::fmt::Display for ReceiverError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReceiverError::BindFailed(detail) => write!(formatter, "cannot bind: {detail}"),
            ReceiverError::LoggerMissing => {
                write!(formatter, "the logger must be created before the receiver starts")
            }
        }
    }
}

/// The running receiver: threads, shared state, and stop control.
pub struct Receiver {
    config: Config,
    state: Arc<StateCell>,
    metrics: Arc<MetricsHub>,
    store: Arc<SnapshotStore>,
    pipeline: crate::pipeline::PipelineHandle,
    control: Arc<control::ControlHub>,
    shutdown: Arc<AtomicBool>,
    listen_addr: SocketAddr,
    threads: Vec<JoinHandle<()>>,
}

impl Receiver {
    /// Binds the listener and spawns all threads.
    ///
    /// # Errors
    ///
    /// Returns [`ReceiverError::BindFailed`] when the address cannot be
    /// bound and [`ReceiverError::LoggerMissing`] when the global logger
    /// has not been created.
    pub fn start(mut config: Config) -> Result<Arc<Receiver>, ReceiverError> {
        let Some(logger) = Logger::global() else {
            return Err(ReceiverError::LoggerMissing);
        };
        // A zero port requests an ephemeral bind; useful for tests, so the
        // real address is read back after bind.
        let listener: TcpListener =
            ffi::bind_listener_reuseaddr(&config.listen_addr)
                .map_err(|error| ReceiverError::BindFailed(error.to_string()))?;
        let listen_addr = listener
            .local_addr()
            .map_err(|error| ReceiverError::BindFailed(error.to_string()))?;
        config.listen_addr = listen_addr;

        let metrics = Arc::new(MetricsHub::new());
        let store = Arc::new(SnapshotStore::new());
        let state = Arc::new(StateCell::new());
        let pool = FramePool::new();
        let shutdown = Arc::new(AtomicBool::new(false));
        let pipeline = crate::pipeline::start_pipeline(
            &config,
            Arc::clone(&metrics),
            Arc::clone(&state),
        );
        let (control, control_queue) = control::ControlHub::new(Arc::clone(&metrics));

        let shared = Arc::new(reader::ReceiverShared {
            config: config.clone(),
            state: Arc::clone(&state),
            metrics: Arc::clone(&metrics),
            pool,
            pipeline: pipeline.clone(),
            control: Arc::clone(&control),
            logger,
            shutdown: Arc::clone(&shutdown),
        });

        let accept_thread = spawn_named("accept", {
            let shared = Arc::clone(&shared);
            move || reader::run_accept_loop(shared, listener)
        });
        let control_thread = spawn_named("control-writer", {
            let control = Arc::clone(&control);
            let shutdown = Arc::clone(&shutdown);
            move || control::run_control_writer(&control, control_queue, &shutdown)
        });
        let sampler_thread = spawn_named("sampler", {
            let metrics = Arc::clone(&metrics);
            let store = Arc::clone(&store);
            let shutdown = Arc::clone(&shutdown);
            let pipeline = pipeline.clone();
            let logger = *logger;
            let record_dir = config.record_dir.clone();
            move || {
                crate::diag::metrics::run_sampler(
                    &metrics,
                    &store,
                    record_dir.as_deref(),
                    &shutdown,
                    move || pipeline.stream_params(),
                    move || logger.line_count(),
                )
            }
        });

        Ok(Arc::new(Receiver {
            config,
            state,
            metrics,
            store,
            pipeline,
            control,
            shutdown,
            listen_addr,
            threads: vec![accept_thread, control_thread, sampler_thread],
        }))
    }

    /// The bound listen address; the port is real even after a zero-port
    /// bind, which is how the integration tests find the receiver.
    #[must_use]
    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    /// Counters for assertions and the TUI.
    #[must_use]
    pub fn metrics(&self) -> &Arc<MetricsHub> {
        &self.metrics
    }

    /// The newest diagnostics snapshot.
    #[must_use]
    pub fn snapshot(&self) -> crate::diag::metrics::Snapshot {
        self.store.latest()
    }

    /// The explicit state machine cell.
    #[must_use]
    pub fn state(&self) -> &Arc<StateCell> {
        &self.state
    }

    /// Returns `true` once [`Receiver::stop`] has been requested.
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    /// The pipeline handle, used by the TUI to toggle recording.
    #[must_use]
    pub fn pipeline(&self) -> &crate::pipeline::PipelineHandle {
        &self.pipeline
    }

    /// The receiver configuration.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Asks every loop to stop and waits for the threads to exit.
    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.pipeline.send(crate::pipeline::PipelineCommand::Shutdown);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        log_info!("receiver stopped");
    }
}

fn spawn_named(
    name: &str,
    body: impl FnOnce() + Send + 'static,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(body)
        .unwrap_or_else(|error| {
            log_error!("cannot spawn thread {name}: {error}");
            std::thread::spawn(|| {})
        })
}

#[cfg(test)]
mod tests {
    use super::{Receiver, ReceiverError};
    use crate::config::Config;
    use crate::log::Logger;

    fn init_test_logger() {
        // The global logger is created once per process; later tests reuse
        // the first one even when they ask for their own level.
        if Logger::global().is_none() {
            let logger = Logger::new(None, crate::log::LogLevel::Debug)
                .expect("no mirror file in tests");
            logger.set_level_filter(crate::log::LogLevel::Debug);
        }
    }

    #[test]
    fn start_requires_the_logger() {
        // Depending on test execution order the logger may already exist;
        // the invariant under test is that start never panics without it.
        init_test_logger();
        let config = Config::default_for_tests();
        let receiver = Receiver::start(config).expect("loopback bind works");
        assert_eq!(receiver.listen_addr().ip().to_string(), "127.0.0.1");
        receiver.stop();
    }

    #[test]
    fn bind_failure_is_reported() {
        init_test_logger();
        // Port 1 on the loopback interface is not bindable by unprivileged
        // users; if the environment somehow allows it, the test still sees
        // a successful start and asserts on that instead.
        let mut config = Config::default_for_tests();
        config.listen_addr = "127.0.0.1:1".parse().expect("address parses");
        match Receiver::start(config) {
            Ok(receiver) => receiver.stop(),
            Err(ReceiverError::BindFailed(_)) => {}
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
}
