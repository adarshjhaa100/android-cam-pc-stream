//! V4L2 device helpers on top of the FFI capability probe.
//!
//! The receiver checks that its configured device exists, is a video-output
//! device, and supports streaming before the first session, so a missing
//! `v4l2loopback` module is a clear startup message instead of a mid-session
//! pipeline failure.

use std::path::{Path, PathBuf};

use crate::ffi::{v4l2_caps, v4l2_query_caps, FfiError};

/// What the receiver learned about one V4L2 device node.
#[derive(Debug, Clone)]
pub struct V4l2Probe {
    /// The node that was probed.
    pub device_path: PathBuf,
    /// Driver name, zero-padded bytes from the ioctl.
    pub driver: [u8; 16],
    /// Card name, zero-padded bytes from the ioctl.
    pub card: [u8; 32],
    /// `true` when the device accepts video output (sink side).
    pub is_video_output: bool,
    /// `true` when the device supports streaming I/O.
    pub is_streaming: bool,
}

impl V4l2Probe {
    /// Returns the driver name as lossy UTF-8 up to the first NUL.
    #[must_use]
    pub fn driver_text(&self) -> String {
        text_up_to_nul(&self.driver)
    }

    /// Returns the card name as lossy UTF-8 up to the first NUL.
    #[must_use]
    pub fn card_text(&self) -> String {
        text_up_to_nul(&self.card)
    }
}

/// Trims zero padding and renders the bytes as UTF-8, lossily.
fn text_up_to_nul(bytes: &[u8]) -> String {
    let used = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..used]).into_owned()
}

/// Probes `device_path` and reports its sink suitability.
///
/// # Errors
///
/// Returns a human-readable [`V4l2Error`] when the node is missing, is not
/// a V4L2 device, or lacks output/streaming capability.
pub fn probe(device_path: &Path) -> Result<V4l2Probe, V4l2Error> {
    let capability = v4l2_query_caps(device_path).map_err(V4l2Error::NotV4l2Device)?;
    let effective_caps = if capability.capabilities & v4l2_caps::DEVICE_CAPS != 0 {
        capability.device_caps
    } else {
        capability.capabilities
    };
    let is_video_output = effective_caps & v4l2_caps::VIDEO_OUTPUT != 0;
    let is_streaming = effective_caps & v4l2_caps::STREAMING != 0;
    if !is_video_output {
        return Err(V4l2Error::NotOutputDevice);
    }
    if !is_streaming {
        return Err(V4l2Error::NoStreaming);
    }
    Ok(V4l2Probe {
        device_path: device_path.to_path_buf(),
        driver: capability.driver,
        card: capability.card,
        is_video_output,
        is_streaming,
    })
}

/// Why a V4L2 probe failed.
#[derive(Debug, PartialEq, Eq)]
pub enum V4l2Error {
    /// The node does not exist or did not answer `VIDIOC_QUERYCAP`.
    NotV4l2Device(String),
    /// The node is not a video-output device.
    NotOutputDevice,
    /// The node does not support streaming I/O.
    NoStreaming,
}

impl V4l2Error {
    /// Returns the operator-facing explanation for the failure.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            V4l2Error::NotV4l2Device(detail) => {
                format!("device did not answer VIDIOC_QUERYCAP: {detail}")
            }
            V4l2Error::NotOutputDevice => {
                "device is not a video-output node; load v4l2loopback".into()
            }
            V4l2Error::NoStreaming => {
                "device does not support streaming I/O".into()
            }
        }
    }
}

impl From<FfiError> for V4l2Error {
    fn from(error: FfiError) -> Self {
        match error {
            FfiError::V4l2(detail) | FfiError::System(detail) => {
                V4l2Error::NotV4l2Device(detail)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::text_up_to_nul;

    #[test]
    fn text_trims_zero_padding() {
        let mut bytes = [0u8; 16];
        bytes[..5].copy_from_slice(b"hello");
        assert_eq!(text_up_to_nul(&bytes), "hello");
    }

    #[test]
    fn text_without_nul_uses_everything() {
        let bytes = *b"1234567890123456";
        assert_eq!(text_up_to_nul(&bytes), "1234567890123456");
    }
}
