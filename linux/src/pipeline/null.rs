//! The no-GStreamer pipeline backend.
//!
//! Without the `gstreamer` feature the receiver still runs the full
//! network, protocol, state, diagnostics, and TUI stack; frames are counted
//! and released instead of decoded. This is the backend used by the test
//! suite and by development environments without GStreamer development
//! files, and it proves that nothing above the backend depends on a
//! display stack.

use std::sync::Arc;

use crate::config::Config;
use crate::diag::metrics::MetricsHub;
use crate::frame_pool::FrameHandle;
use crate::net::protocol::StreamParams;
use crate::pipeline::{PipelineBackend, PipelineError};
use crate::time_util::epoch_millis_now;

/// Counts frames and estimates latency without rendering anything.
pub struct NullBackend {
    metrics: Arc<MetricsHub>,
    params: Option<StreamParams>,
    recording_active: bool,
    recording_bytes: u64,
}

impl NullBackend {
    /// Creates the backend; `config` is accepted for signature parity.
    #[must_use]
    pub fn new(_config: &Config, metrics: Arc<MetricsHub>) -> Self {
        NullBackend {
            metrics,
            params: None,
            recording_active: false,
            recording_bytes: 0,
        }
    }
}

impl PipelineBackend for NullBackend {
    fn configure(&mut self, params: StreamParams) -> Result<(), PipelineError> {
        self.params = Some(params);
        Ok(())
    }

    fn push(&mut self, frame: &FrameHandle) -> Result<(), PipelineError> {
        if self.params.is_none() {
            return Err(PipelineError::NotConfigured);
        }
        let frame_bytes = u64::from(frame.meta.frame_bytes);
        if self.recording_active {
            self.recording_bytes = self.recording_bytes.wrapping_add(frame_bytes);
            self.metrics.count_recording_bytes(frame_bytes);
        }
        self.metrics.count_frame_decoded();
        self.metrics.count_frame_sink();
        // The sender stamps pts as Unix wall-clock microseconds, so the
        // receive gap is a fair lower-bound latency estimate.
        let now_us = u64::try_from(epoch_millis_now().unwrap_or_default().saturating_mul(1000));
        if let Ok(now_us) = now_us {
            if frame.meta.pts_us > 0 && frame.meta.pts_us <= now_us {
                self.metrics.publish_latency_us(now_us - frame.meta.pts_us);
            }
        }
        Ok(())
    }

    fn start_recording(&mut self) -> Result<(), PipelineError> {
        self.recording_active = true;
        Ok(())
    }

    fn stop_recording(&mut self) -> Result<(), PipelineError> {
        self.recording_active = false;
        Ok(())
    }

    fn shutdown(&mut self) {
        self.recording_active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::NullBackend;
    use crate::config::Config;
    use crate::diag::metrics::MetricsHub;
    use crate::frame_pool::{FrameMeta, FramePool, FRAME_FLAG_KEYFRAME};
    use crate::net::protocol::{StreamParams, CODEC_H264};
    use crate::pipeline::{PipelineBackend, PipelineError};
    use std::sync::Arc;

    fn backend_with_caps() -> (NullBackend, std::sync::Arc<MetricsHub>) {
        let metrics = Arc::new(MetricsHub::new());
        let mut backend = NullBackend::new(&Config::default_for_tests(), Arc::clone(&metrics));
        let params = StreamParams {
            codec: CODEC_H264,
            width: 3840,
            height: 2160,
            fps: 30,
            rotation: 0,
            flags: 0,
        };
        backend.configure(params).expect("caps are valid");
        (backend, metrics)
    }

    #[test]
    fn frames_before_caps_are_rejected() {
        let metrics = Arc::new(MetricsHub::new());
        let mut backend = NullBackend::new(&Config::default_for_tests(), metrics);
        let pool = FramePool::new();
        let frame = FramePool::acquire(
            &pool,
            FrameMeta {
                frame_bytes: 4,
                pts_us: 0,
                flags: FRAME_FLAG_KEYFRAME,
            },
        )
        .expect("slot");
        assert_eq!(
            backend.push(&frame),
            Err(PipelineError::NotConfigured)
        );
    }

    #[test]
    fn frames_after_caps_are_counted() {
        let (mut backend, metrics) = backend_with_caps();
        let pool = FramePool::new();
        let frame = FramePool::acquire(
            &pool,
            FrameMeta {
                frame_bytes: 1500,
                pts_us: 1,
                flags: FRAME_FLAG_KEYFRAME,
            },
        )
        .expect("slot");
        backend.push(&frame).expect("frame accepted");
        assert_eq!(metrics.frames_decoded(), 1);
        assert_eq!(metrics.frames_sink(), 1);
    }
}
