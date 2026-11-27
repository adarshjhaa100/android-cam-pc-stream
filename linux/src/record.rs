//! Recording file naming and free-space checks.
//!
//! Recording muxes the already-encoded stream; this module only decides
//! where the file lands and whether the volume can hold it. Names are UTC
//! and say so in the documentation because local time would need `TZ`
//! parsing, which the dependency budget forbids.

use std::path::{Path, PathBuf};

use crate::ffi;
use crate::net::protocol::{CODEC_H264, CODEC_HEVC};
use crate::time_util::{civil_from_epoch_millis, epoch_millis_now, format_compact};

/// Recording container format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordFormat {
    /// Matroska; the default for crash resilience.
    Mkv,
    /// MP4; finalized on stop, less resilient mid-write.
    Mp4,
}

impl RecordFormat {
    /// Parses a format name used by `--record-format` and config files.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::UnknownFormat`] for any other name.
    pub fn parse(text: &str) -> Result<Self, RecordError> {
        match text {
            "mkv" => Ok(RecordFormat::Mkv),
            "mp4" => Ok(RecordFormat::Mp4),
            _ => Err(RecordError::UnknownFormat),
        }
    }

    /// Returns the file extension including the dot.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            RecordFormat::Mkv => ".mkv",
            RecordFormat::Mp4 => ".mp4",
        }
    }
}

/// Recording planning failures.
#[derive(Debug, PartialEq, Eq)]
pub enum RecordError {
    /// The format name was neither `mkv` nor `mp4`.
    UnknownFormat,
    /// Free space could not be queried.
    FreeSpaceUnknown(String),
    /// The volume has less free space than the recording needs.
    FreeSpaceLow {
        /// What was available, in bytes.
        free_bytes: u64,
        /// What the check required, in bytes.
        required_bytes: u64,
    },
}

/// Bytes of headroom required before a recording may start.
pub const RECORDING_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024;

/// Builds `phonecam_YYYYMMDD_HHMMSS_WxH_FPS_CODEC.ext` in `directory`.
#[must_use]
pub fn build_recording_path(
    directory: &Path,
    codec: u8,
    width: u16,
    height: u16,
    fps: u8,
    format: RecordFormat,
) -> PathBuf {
    let stamp = epoch_millis_now().unwrap_or_default();
    let date_time = civil_from_epoch_millis(stamp);
    let codec_text = match codec {
        CODEC_H264 => "h264",
        CODEC_HEVC => "h265",
        _ => "unknown",
    };
    let file_name = format!(
        "phonecam_{stamp}_{width}x{height}_{fps}_{codec_text}{extension}",
        stamp = format_compact(&date_time),
        extension = format.extension()
    );
    directory.join(file_name)
}

/// Verifies that `directory` exists and has at least
/// [`RECORDING_HEADROOM_BYTES`] free.
///
/// # Errors
///
/// Returns a [`RecordError`] when the volume cannot be queried or is too
/// full; recording is refused rather than started and failed mid-file.
pub fn ensure_free_space(directory: &Path) -> Result<(), RecordError> {
    let free_bytes =
        ffi::statvfs_free_bytes(directory).map_err(RecordError::FreeSpaceUnknown)?;
    if free_bytes < RECORDING_HEADROOM_BYTES {
        return Err(RecordError::FreeSpaceLow {
            free_bytes,
            required_bytes: RECORDING_HEADROOM_BYTES,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{build_recording_path, ensure_free_space, RecordError, RecordFormat, RECORDING_HEADROOM_BYTES};
    use std::path::Path;

    #[test]
    fn formats_parse_and_extend() {
        assert_eq!(RecordFormat::parse("mkv"), Ok(RecordFormat::Mkv));
        assert_eq!(RecordFormat::parse("mp4"), Ok(RecordFormat::Mp4));
        assert_eq!(RecordFormat::parse("webm"), Err(RecordError::UnknownFormat));
        assert_eq!(RecordFormat::Mkv.extension(), ".mkv");
    }

    #[test]
    fn file_name_carry_stream_identity() {
        let path = build_recording_path(
            Path::new("/tmp/opencode/videos"),
            crate::net::protocol::CODEC_HEVC,
            3840,
            2160,
            30,
            RecordFormat::Mkv,
        );
        let name = path.file_name().expect("path has a file name");
        let name = name.to_string_lossy();
        assert!(name.starts_with("phonecam_2"), "name is {name}");
        assert!(name.ends_with("_3840x2160_30_h265.mkv"), "name is {name}");
    }

    #[test]
    fn missing_directory_reports_low_space() {
        let error = ensure_free_space(Path::new("/nonexistent-receiver-test-dir"))
            .expect_err("directory does not exist");
        assert!(matches!(error, RecordError::FreeSpaceUnknown(_)));
    }

    #[test]
    fn headroom_is_one_gibibyte() {
        assert_eq!(RECORDING_HEADROOM_BYTES, 1024 * 1024 * 1024);
    }
}
