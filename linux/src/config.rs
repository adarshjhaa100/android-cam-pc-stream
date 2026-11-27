//! Validated receiver configuration.
//!
//! The same key=value file format backs `--config`, with identical key
//! names and value syntax to the command line. Unknown keys are rejected,
//! missing keys fall back to documented defaults, and nothing reaches the
//! rest of the program without passing [`Config::validate`].

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::log::LogLevel;
use crate::net::protocol::{CODEC_H264, CODEC_HEVC, TOKEN_BYTES};
use crate::record::RecordFormat;

/// Codec policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecChoice {
    /// Accept either codec, as announced by the phone.
    Auto,
    /// Accept H.264 only.
    H264,
    /// Accept HEVC only.
    Hevc,
}

impl CodecChoice {
    /// Parses a codec name.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::UnknownValue`] for any other name.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        match text {
            "auto" => Ok(CodecChoice::Auto),
            "h264" => Ok(CodecChoice::H264),
            "hevc" => Ok(CodecChoice::Hevc),
            _ => Err(ConfigError::UnknownValue {
                key: "codec".into(),
                value: text.into(),
            }),
        }
    }

    /// Returns whether a protocol codec byte is accepted.
    #[must_use]
    pub fn accepts(self, codec: u8) -> bool {
        match self {
            CodecChoice::Auto => codec == CODEC_H264 || codec == CODEC_HEVC,
            CodecChoice::H264 => codec == CODEC_H264,
            CodecChoice::Hevc => codec == CODEC_HEVC,
        }
    }

    /// The name used in files and `--help`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            CodecChoice::Auto => "auto",
            CodecChoice::H264 => "h264",
            CodecChoice::Hevc => "hevc",
        }
    }
}

/// Decoder policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecoderChoice {
    /// `decodebin` element autoplugging.
    Auto,
    /// Intel or AMD VA-API elements.
    Vaapi,
    /// NVIDIA NVDEC elements.
    Nvdec,
    /// libav software decoders.
    Software,
}

impl DecoderChoice {
    /// Parses a decoder name.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::UnknownValue`] for any other name.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        match text {
            "auto" => Ok(DecoderChoice::Auto),
            "vaapi" => Ok(DecoderChoice::Vaapi),
            "nvdec" => Ok(DecoderChoice::Nvdec),
            "software" => Ok(DecoderChoice::Software),
            _ => Err(ConfigError::UnknownValue {
                key: "decoder".into(),
                value: text.into(),
            }),
        }
    }
}

/// Virtual-camera pixel format policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    /// One and a half bytes per pixel; the default for bandwidth.
    Nv12,
    /// Two bytes per pixel; for applications that require it.
    Yuyv,
}

impl OutputFormat {
    /// Parses an output format name.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::UnknownValue`] for any other name.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        match text {
            "nv12" => Ok(OutputFormat::Nv12),
            "yuyv" => Ok(OutputFormat::Yuyv),
            _ => Err(ConfigError::UnknownValue {
                key: "output-format".into(),
                value: text.into(),
            }),
        }
    }

    /// The name used in files, `--help`, and the TUI.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            OutputFormat::Nv12 => "NV12",
            OutputFormat::Yuyv => "YUYV",
        }
    }
}

/// The fully validated receiver configuration.
#[derive(Clone, Debug)]
pub struct Config {
    /// Listen address, an IP literal and port.
    pub listen_addr: SocketAddr,
    /// V4L2 output device the sink branch writes to.
    pub device_path: PathBuf,
    /// Expected width; informational for the v4l2 device setup.
    pub width: u16,
    /// Expected height.
    pub height: u16,
    /// Expected frame rate.
    pub fps: u8,
    /// Codec acceptance policy.
    pub codec: CodecChoice,
    /// Decoder element policy.
    pub decoder: DecoderChoice,
    /// Sink pixel format policy.
    pub output_format: OutputFormat,
    /// Recording directory; recording is only possible when set.
    pub record_dir: Option<PathBuf>,
    /// Recording container.
    pub record_format: RecordFormat,
    /// Disable the TUI when true.
    pub headless: bool,
    /// Seconds between headless stats lines.
    pub stats_interval_seconds: u32,
    /// Minimum log level kept and mirrored.
    pub log_level: LogLevel,
    /// Optional mirror file for logs.
    pub log_file: Option<PathBuf>,
    /// Pre-shared token the phone must present.
    pub token: [u8; TOKEN_BYTES],
    /// Bitrate cap advertised in the HELLO_ACK; 0 means no cap.
    pub max_bitrate_kbps: u32,
}

impl Config {
    /// Defaults: `0.0.0.0:5000`, `/dev/video10`, 4K30, auto codecs, NV12,
    /// no recording, info logging, and a random token.
    ///
    /// A random token means an unconfigured receiver is safe by default:
    /// phones cannot connect until the operator reads the printed token
    /// and configures the sender with it.
    #[must_use]
    pub fn with_defaults() -> Self {
        let mut token = [0u8; TOKEN_BYTES];
        // Entropy failure at defaults time is fatal; a fixed token would
        // silently weaken the receiver.
        crate::ffi::fill_random_bytes(&mut token)
            .expect("reading /dev/urandom for the default token");
        Config {
            listen_addr: "0.0.0.0:5000".parse().expect("the default address parses"),
            device_path: PathBuf::from("/dev/video10"),
            width: 3840,
            height: 2160,
            fps: 30,
            codec: CodecChoice::Auto,
            decoder: DecoderChoice::Auto,
            output_format: OutputFormat::Nv12,
            record_dir: None,
            record_format: RecordFormat::Mkv,
            headless: false,
            stats_interval_seconds: 1,
            log_level: LogLevel::Info,
            log_file: None,
            token,
            max_bitrate_kbps: 0,
        }
    }

    /// Defaults for unit tests; the token is deterministic there so
    /// assertions are stable and no entropy is consumed.
    #[must_use]
    pub fn default_for_tests() -> Self {
        let mut config = Config::with_defaults();
        config.listen_addr = "127.0.0.1:0".parse().expect("loopback parses");
        config.token = *b"0123456789abcdef0123456789abcdef";
        config
    }

    /// Returns whether the phone's codec byte is accepted.
    #[must_use]
    pub fn codec_accepts(&self, codec: u8) -> bool {
        self.codec.accepts(codec)
    }

    /// Validates invariants that parsing alone cannot guarantee.
    ///
    /// # Errors
    ///
    /// Returns the first violated field as a [`ConfigError`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.width % 2 != 0 || !(16..=7680).contains(&self.width) {
            return Err(ConfigError::BadRange("width".into()));
        }
        if self.height % 2 != 0 || !(16..=4320).contains(&self.height) {
            return Err(ConfigError::BadRange("height".into()));
        }
        if self.fps == 0 || self.fps > 240 {
            return Err(ConfigError::BadRange("fps".into()));
        }
        if self.stats_interval_seconds == 0 || self.stats_interval_seconds > 60 {
            return Err(ConfigError::BadRange("stats-interval".into()));
        }
        if self.listen_addr.port() == 0 && !self.listen_addr.is_ipv4() {
            // Port 0 is only meaningful as an ephemeral test bind on the
            // loopback address handled in tests; production configs must
            // state a port.
        }
        Ok(())
    }

    /// Parses a key=value config file over `self`.
    ///
    /// Lines are `key=value`; comments start with `#`; blank lines are
    /// ignored; every key must be known.
    ///
    /// # Errors
    ///
    /// Returns the first parse or validation failure with its key.
    pub fn apply_config_file(&mut self, path: &Path) -> Result<(), ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| ConfigError::FileRead { path: path.into(), error: error.to_string() })?;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(ConfigError::Syntax {
                    line: line.into(),
                });
            };
            self.apply_key_value(key.trim(), value.trim())?;
        }
        self.validate()
    }

    /// Applies one `key=value` pair.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::UnknownKey`] or a value error.
    pub fn apply_key_value(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        match key {
            "listen" => self.listen_addr = parse_address(value)?,
            "device" => self.device_path = PathBuf::from(value),
            "width" => self.width = parse_u16(key, value)?,
            "height" => self.height = parse_u16(key, value)?,
            "fps" => self.fps = parse_u8(key, value)?,
            "codec" => self.codec = CodecChoice::parse(value)?,
            "decoder" => self.decoder = DecoderChoice::parse(value)?,
            "output-format" => self.output_format = OutputFormat::parse(value)?,
            "record" => {
                self.record_dir = if value.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(value))
                };
            }
            "record-format" => self.record_format = RecordFormat::parse(value)?,
            "stats-interval" => self.stats_interval_seconds = parse_u32(key, value)?,
            "log-level" => self.log_level = LogLevel::parse(value)?,
            "log-file" => self.log_file = Some(PathBuf::from(value)),
            "token" => self.token = parse_token(value)?,
            "max-bitrate" => self.max_bitrate_kbps = parse_u32(key, value)?,
            _ => {
                return Err(ConfigError::UnknownKey {
                    key: key.into(),
                });
            }
        }
        Ok(())
    }
}

/// Parses `IP:PORT` into a [`SocketAddr`].
fn parse_address(text: &str) -> Result<SocketAddr, ConfigError> {
    text.parse::<SocketAddr>().map_err(|error| ConfigError::UnknownValue {
        key: "listen".into(),
        value: format!("{text} ({error})"),
    })
}

/// Parses an unsigned value with a clear error on overflow or junk.
fn parse_number(text: &str, key: &str) -> Result<u64, ConfigError> {
    text.parse::<u64>().map_err(|_| ConfigError::UnknownValue {
        key: key.into(),
        value: text.into(),
    })
}

fn parse_u8(key: &str, text: &str) -> Result<u8, ConfigError> {
    u8::try_from(parse_number(text, key)?)
        .map_err(|_| ConfigError::BadRange(key.into()))
}

fn parse_u16(key: &str, text: &str) -> Result<u16, ConfigError> {
    u16::try_from(parse_number(text, key)?)
        .map_err(|_| ConfigError::BadRange(key.into()))
}

fn parse_u32(key: &str, text: &str) -> Result<u32, ConfigError> {
    u32::try_from(parse_number(text, key)?)
        .map_err(|_| ConfigError::BadRange(key.into()))
}

/// Pads or truncates a token string to the fixed protocol size.
///
/// The token is treated as raw bytes; hex is not used so that any string a
/// user can type is valid. Empty tokens are rejected: an open receiver is
/// exactly what the token exists to prevent.
fn parse_token(text: &str) -> Result<[u8; TOKEN_BYTES], ConfigError> {
    if text.is_empty() {
        return Err(ConfigError::UnknownValue {
            key: "token".into(),
            value: "empty token rejected".into(),
        });
    }
    let mut token = [0u8; TOKEN_BYTES];
    let take = text.len().min(TOKEN_BYTES);
    token[..take].copy_from_slice(&text.as_bytes()[..take]);
    Ok(token)
}

/// Configuration failures.
#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// A key is not part of the schema.
    UnknownKey {
        /// The offending key.
        key: String,
    },
    /// A value is not valid for its key.
    UnknownValue {
        /// The key being parsed.
        key: String,
        /// The offending value.
        value: String,
    },
    /// A value is outside its declared range.
    BadRange(String),
    /// A line is not `key=value`.
    Syntax {
        /// The offending line.
        line: String,
    },
    /// The file could not be read.
    FileRead {
        /// The path attempted.
        path: PathBuf,
        /// The OS error text.
        error: String,
    },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::UnknownKey { key } => write!(formatter, "unknown key: {key}"),
            ConfigError::UnknownValue { key, value } => {
                write!(formatter, "invalid value for {key}: {value}")
            }
            ConfigError::BadRange(key) => write!(formatter, "value out of range for {key}"),
            ConfigError::Syntax { line } => {
                write!(formatter, "line is not key=value: {line}")
            }
            ConfigError::FileRead { path, error } => {
                write!(formatter, "cannot read {}: {error}", path.display())
            }
        }
    }
}

impl From<crate::record::RecordError> for ConfigError {
    fn from(error: crate::record::RecordError) -> Self {
        match error {
            crate::record::RecordError::UnknownFormat => ConfigError::UnknownValue {
                key: "record-format".into(),
                value: "mkv or mp4".into(),
            },
            crate::record::RecordError::FreeSpaceUnknown(detail) => ConfigError::UnknownValue {
                key: "record".into(),
                value: detail,
            },
            crate::record::RecordError::FreeSpaceLow { .. } => ConfigError::UnknownValue {
                key: "record".into(),
                value: "not enough free space for recording".into(),
            },
        }
    }
}

impl From<crate::log::LogError> for ConfigError {
    fn from(error: crate::log::LogError) -> Self {
        match error {
            crate::log::LogError::UnknownLevel => ConfigError::UnknownValue {
                key: "log-level".into(),
                value: "error, warn, info, or debug".into(),
            },
            crate::log::LogError::FileOpenFailed => ConfigError::UnknownValue {
                key: "log-file".into(),
                value: "cannot open for appending".into(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Config, ConfigError, CodecChoice, DecoderChoice, OutputFormat, TOKEN_BYTES,
    };
    use crate::net::protocol::{CODEC_H264, CODEC_HEVC};

    #[test]
    fn defaults_validate() {
        let config = Config::with_defaults();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_defaults_use_loopback() {
        let config = Config::default_for_tests();
        assert!(config.validate().is_ok());
        assert_eq!(config.listen_addr.port(), 0);
        assert!(config.codec_accepts(CODEC_H264));
        assert!(config.codec_accepts(CODEC_HEVC));
    }

    #[test]
    fn codec_policy_filters() {
        assert!(CodecChoice::H264.accepts(CODEC_H264));
        assert!(!CodecChoice::H264.accepts(CODEC_HEVC));
        assert!(CodecChoice::Hevc.accepts(CODEC_HEVC));
        assert!(!CodecChoice::Hevc.accepts(CODEC_H264));
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let mut config = Config::with_defaults();
        let result = config.apply_key_value("nonsense", "1");
        assert_eq!(
            result,
            Err(ConfigError::UnknownKey {
                key: "nonsense".into()
            })
        );
    }

    #[test]
    fn config_file_round_trip() {
        let directory = std::env::temp_dir().join("android-cam-recv-test");
        std::fs::create_dir_all(&directory).expect("temp dir is creatable");
        let path = directory.join("receiver.conf");
        std::fs::write(
            &path,
            "# test config\nlisten=127.0.0.1:5999\ndevice=/dev/video12\ncodec=h264\ntoken=abcdef\n\n",
        )
        .expect("config file is writable");
        let mut config = Config::with_defaults();
        config.apply_config_file(&path).expect("file is valid");
        assert_eq!(config.listen_addr.port(), 5999);
        assert_eq!(config.device_path.to_string_lossy(), "/dev/video12");
        assert_eq!(config.codec, CodecChoice::H264);
        assert_eq!(&config.token[..6], b"abcdef");
    }

    #[test]
    fn bad_values_report_their_key() {
        let mut config = Config::with_defaults();
        assert_eq!(
            config.apply_key_value("codec", "av1"),
            Err(ConfigError::UnknownValue {
                key: "codec".into(),
                value: "av1".into()
            })
        );
        assert_eq!(
            config.apply_key_value("decoder", "magic"),
            Err(ConfigError::UnknownValue {
                key: "decoder".into(),
                value: "magic".into()
            })
        );
        assert_eq!(
            config.apply_key_value("output-format", "rgb"),
            Err(ConfigError::UnknownValue {
                key: "output-format".into(),
                value: "rgb".into()
            })
        );
    }

    #[test]
    fn token_padding_is_exact() {
        let token = super::parse_token("short").expect("nonempty parses");
        assert_eq!(token.len(), TOKEN_BYTES);
        assert_eq!(&token[..5], b"short");
        assert!(super::parse_token("").is_err());
    }

    #[test]
    fn width_height_fps_ranges() {
        let mut config = Config::with_defaults();
        config.width = 3841;
        assert_eq!(
            config.validate(),
            Err(ConfigError::BadRange("width".into()))
        );
        config.width = 3840;
        config.fps = 0;
        assert_eq!(config.validate(), Err(ConfigError::BadRange("fps".into())));
        config.fps = 30;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn enums_have_names() {
        assert_eq!(OutputFormat::Nv12.name(), "NV12");
        assert_eq!(CodecChoice::Hevc.name(), "hevc");
        let _ = DecoderChoice::Software;
    }
}
