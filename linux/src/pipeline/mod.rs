//! The pipeline boundary and feeder thread.
//!
//! The session reader pushes pool frames into a bounded command channel;
//! one feeder thread owns the actual backend and applies commands in
//! order. The backend is the null counter backend by default, and the
//! real GStreamer pipeline when the `gstreamer` feature is enabled. Either
//! way the contract is identical, and nothing here allocates per frame.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use crate::config::{Config, DecoderChoice};
use crate::diag::metrics::MetricsHub;
use crate::frame_pool::FrameHandle;
use crate::net::protocol::{StreamParams, CODEC_H264, CODEC_HEVC};
use crate::state::{ReceiverState, StateCell};
use crate::{log_debug, log_error, log_info, log_warn};

#[cfg(feature = "gstreamer")]
pub mod gst;
pub mod null;

/// Depth of the frame/command queue; the same bound as the pool, so a full
/// queue and an exhausted pool degrade at the same point.
pub const PIPELINE_QUEUE_DEPTH: usize = 4;

/// Commands into the feeder thread.
#[derive(Debug)]
pub enum PipelineCommand {
    /// New caps for the stream; rebuilds the backend.
    Configure(StreamParams),
    /// One pooled encoded frame.
    Frame(FrameHandle),
    /// Start or stop the recording branch.
    SetRecording(bool),
    /// Stop the backend and exit the feeder.
    Shutdown,
}

/// Why a frame could not be queued.
pub enum TrySendFrameError {
    /// The bounded queue is full; the frame inside must be dropped.
    QueueFull(FrameHandle),
    /// The feeder thread is gone; the session must end.
    Gone(FrameHandle),
}

/// Shared, inspectable pipeline state for diagnostics.
#[derive(Clone, Debug, Default)]
pub struct PipelinePublic {
    /// Caps of the current stream, when configured.
    pub params: Option<StreamParams>,
    /// Whether the recording branch is active.
    pub recording: bool,
}

/// Handle used by the reader and TUI to drive the pipeline.
#[derive(Clone)]
pub struct PipelineHandle {
    queue: SyncSender<PipelineCommand>,
    shared: Arc<PipelineShared>,
}

/// State shared between the handle and the feeder thread.
pub struct PipelineShared {
    public: Mutex<PipelinePublic>,
    metrics: Arc<MetricsHub>,
    state: Arc<StateCell>,
}

impl PipelineHandle {
    /// Sends a control-plane command, dropping with a warning when full.
    ///
    /// Configure and recording toggles are rare; losing one is logged and
    /// self-corrects on the next event rather than blocking the reader.
    pub fn send(&self, command: PipelineCommand) {
        match self.queue.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                log_error!("pipeline queue full; command dropped");
            }
            Err(TrySendError::Disconnected(_)) => {
                log_error!("pipeline feeder is gone; command dropped");
            }
        }
    }

    /// Tries to queue one frame without ever blocking.
    ///
    /// # Errors
    ///
    /// Returns the frame inside the error so the caller can drop it, which
    /// releases the pool slot.
    pub fn try_send_frame(&self, frame: FrameHandle) -> Result<(), TrySendFrameError> {
        match self.queue.try_send(PipelineCommand::Frame(frame)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(command)) => match command {
                PipelineCommand::Frame(frame) => Err(TrySendFrameError::QueueFull(frame)),
                other => {
                    log_debug!("unexpected queued command dropped: {other:?}");
                    Err(TrySendFrameError::QueueFull(released_frame_marker()))
                }
            },
            Err(TrySendError::Disconnected(command)) => match command {
                PipelineCommand::Frame(frame) => Err(TrySendFrameError::Gone(frame)),
                other => {
                    log_debug!("unexpected queued command dropped: {other:?}");
                    Err(TrySendFrameError::Gone(released_frame_marker()))
                }
            },
        }
    }

    /// Starts or stops the recording branch.
    pub fn set_recording(&self, active: bool) {
        self.send(PipelineCommand::SetRecording(active));
    }

    /// Returns the current public state.
    #[must_use]
    pub fn public(&self) -> PipelinePublic {
        self.shared
            .public
            .lock()
            .expect("pipeline state is not poisoned")
            .clone()
    }

    /// Returns the live stream parameters for the diagnostics snapshot.
    #[must_use]
    pub fn stream_params(&self) -> Option<StreamParams> {
        self.public().params
    }
}

/// Placeholder frame for error arms that already released their frame.
///
/// The value exists only so the error enum stays uniform; callers drop it
/// immediately, and the pool slot was already accounted for.
fn released_frame_marker() -> FrameHandle {
    unreachable!("frame-carrying error arms always carry a real frame")
}

/// Creates the pipeline pair and spawns the feeder thread.
///
/// The feeder owns the backend exclusively; the handle is safe to clone
/// into every thread.
#[must_use]
pub fn start_pipeline(
    config: &Config,
    metrics: Arc<MetricsHub>,
    state: Arc<StateCell>,
) -> PipelineHandle {
    let (queue_sender, queue_receiver) = sync_channel::<PipelineCommand>(PIPELINE_QUEUE_DEPTH);
    let shared = Arc::new(PipelineShared {
        public: Mutex::new(PipelinePublic {
            params: None,
            recording: false,
        }),
        metrics: Arc::clone(&metrics),
        state: Arc::clone(&state),
    });
    metrics.publish_queue_capacity(PIPELINE_QUEUE_DEPTH as u8);
    let feeder_shared = Arc::clone(&shared);
    let feeder_config = config.clone();
    std::thread::Builder::new()
        .name("pipeline-feeder".into())
        .spawn(move || run_feeder(feeder_config, feeder_shared, queue_receiver))
        .expect("spawning the pipeline feeder is startup work");
    PipelineHandle {
        queue: queue_sender,
        shared,
    }
}

/// The feeder loop: apply commands in order until shutdown.
fn run_feeder(config: Config, shared: Arc<PipelineShared>, queue: Receiver<PipelineCommand>) {
    #[cfg(feature = "gstreamer")]
    let mut backend = super::gst::GstBackend::new(&config, Arc::clone(&shared.metrics));
    #[cfg(not(feature = "gstreamer"))]
    let mut backend = null::NullBackend::new(&config, Arc::clone(&shared.metrics));
    while let Ok(command) = queue.recv() {
        match command {
            PipelineCommand::Configure(params) => configure_backend(&shared, &mut backend, params),
            PipelineCommand::Frame(frame) => {
                shared.metrics.frame_dequeued();
                push_frame(&shared, &mut backend, frame);
            }
            PipelineCommand::SetRecording(active) => {
                set_recording(&shared, &mut backend, active);
            }
            PipelineCommand::Shutdown => break,
        }
    }
    backend.shutdown();
    log_info!("pipeline feeder exited");
}

fn configure_backend(
    shared: &Arc<PipelineShared>,
    backend: &mut dyn PipelineBackend,
    params: StreamParams,
) {
    // Reconfiguring is short and the reader keeps running; the state cell
    // records it for the TUI, and both moves are legal from streaming.
    shared
        .state
        .transition_if_legal(ReceiverState::Reconfiguring);
    let configure_result = backend.configure(params);
    shared.state.transition_if_legal(ReceiverState::Streaming);
    match configure_result {
        Ok(()) => {
            let mut public = shared.public.lock().expect("pipeline state is not poisoned");
            public.params = Some(params);
        }
        Err(error) => {
            log_error!("pipeline reconfiguration failed: {error:?}");
        }
    }
}

fn push_frame(shared: &Arc<PipelineShared>, backend: &mut dyn PipelineBackend, frame: FrameHandle) {
    if let Err(error) = backend.push(&frame) {
        log_warn!("pipeline rejected a frame: {error:?}");
        shared.metrics.count_frame_dropped();
    }
}

fn set_recording(shared: &Arc<PipelineShared>, backend: &mut dyn PipelineBackend, active: bool) {
    let result = if active {
        backend.start_recording()
    } else {
        backend.stop_recording()
    };
    match result {
        Ok(()) => {
            let mut public = shared.public.lock().expect("pipeline state is not poisoned");
            public.recording = active;
            shared.metrics.publish_record_active(active);
            log_info!("recording {}", if active { "started" } else { "stopped" });
        }
        Err(error) => {
            log_error!("recording toggle failed; streaming continues: {error:?}");
            shared.metrics.publish_record_active(false);
        }
    }
}

/// Operational failures inside a backend.
#[derive(Debug, PartialEq, Eq)]
pub enum PipelineError {
    /// No caps have arrived yet; frames cannot be parsed.
    NotConfigured,
    /// The backend rejected the caps.
    BadCaps(StreamParams),
    /// The backend failed to build or restart its graph.
    BuildFailed(String),
    /// The backend failed while pushing a frame.
    PushFailed(String),
    /// Recording was requested but the path or space check failed.
    RecordingUnavailable(String),
}

/// The backend contract shared by the null and GStreamer implementations.
pub trait PipelineBackend {
    /// Installs new caps, rebuilding whatever the backend needs.
    ///
    /// # Errors
    ///
    /// Returns [`PipelineError::BadCaps`] or [`PipelineError::BuildFailed`].
    fn configure(&mut self, params: StreamParams) -> Result<(), PipelineError>;

    /// Consumes one pooled frame.
    ///
    /// # Errors
    ///
    /// Returns [`PipelineError::NotConfigured`] or
    /// [`PipelineError::PushFailed`].
    fn push(&mut self, frame: &FrameHandle) -> Result<(), PipelineError>;

    /// Starts the recording branch.
    ///
    /// # Errors
    ///
    /// Returns [`PipelineError::RecordingUnavailable`] when recording cannot
    /// start; the stream continues either way.
    fn start_recording(&mut self) -> Result<(), PipelineError>;

    /// Stops the recording branch.
    ///
    /// # Errors
    ///
    /// Returns [`PipelineError::PushFailed`] when the muxer could not be
    /// finalized.
    fn stop_recording(&mut self) -> Result<(), PipelineError>;

    /// Releases backend resources.
    fn shutdown(&mut self);
}

/// Maps a codec byte to its GStreamer caps name; used by both backends.
#[must_use]
pub fn codec_caps_name(codec: u8) -> Option<&'static str> {
    match codec {
        CODEC_H264 => Some("video/x-h264"),
        CODEC_HEVC => Some("video/x-h265"),
        _ => None,
    }
}

/// Maps the configured decoder choice to element names for launch strings.
#[must_use]
pub fn decoder_element(choice: DecoderChoice, codec: u8) -> String {
    let prefix = match codec {
        CODEC_H264 => "h264",
        CODEC_HEVC => "h265",
        _ => return "decodebin".into(),
    };
    match choice {
        DecoderChoice::Auto => "decodebin".into(),
        DecoderChoice::Vaapi => format!("va{prefix}dec"),
        DecoderChoice::Nvdec => format!("nv{prefix}dec"),
        DecoderChoice::Software => format!("avdec_{prefix}"),
    }
}
