//! Explicit long-option command line parsing.
//!
//! No `clap`: the flag set is small, errors are reported with the flag
//! name, and long-only options keep the grammar unambiguous. `--flag value`
//! and `--flag=value` are both accepted.

use crate::config::{Config, ConfigError};
use crate::log::LogLevel;

/// What the main function should do after parsing.
#[derive(Clone, Debug)]
pub enum CliAction {
    /// Print usage and exit successfully.
    ShowHelp,
    /// Print the version banner and exit successfully.
    ShowVersion,
    /// Probe the V4L2 device and exit with its status.
    ProbeDevice(std::path::PathBuf),
    /// List available decoder elements, if GStreamer support is compiled.
    ListDecoders,
    /// Run the receiver with the given configuration.
    Run(Box<Config>),
}

/// Command line parsing failures.
#[derive(Debug, PartialEq, Eq)]
pub enum CliError {
    /// The flag is not known to the parser.
    UnknownFlag(String),
    /// The flag needs a value that is missing.
    MissingValue(String),
    /// The value was rejected by configuration validation.
    InvalidValue {
        /// The flag being parsed.
        flag: String,
        /// The offending value.
        value: String,
    },
}

impl CliError {
    /// The operator-facing explanation.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            CliError::UnknownFlag(flag) => format!("unknown flag: {flag}"),
            CliError::MissingValue(flag) => format!("flag {flag} needs a value"),
            CliError::InvalidValue { flag, value } => {
                format!("invalid value for {flag}: {value}")
            }
        }
    }
}

/// The usage text printed by `--help`.
#[must_use]
pub fn usage_text() -> String {
    format!(
        "android-cam-recv {version}\n\
\n\
Usage: android-cam-recv [flags]\n\
\n\
Flags (long only; `--flag value` or `--flag=value`):\n\
  --listen IP:PORT            Listen address (default 0.0.0.0:5000)\n\
  --device PATH               V4L2 output device (default /dev/video10)\n\
  --width PIXELS              Expected width (default 3840)\n\
  --height PIXELS             Expected height (default 2160)\n\
  --fps FRAMES                Expected frame rate (default 30)\n\
  --codec auto|h264|hevc      Codec the phone may use (default auto)\n\
  --decoder auto|vaapi|nvdec|software\n\
                              Decoder policy (default auto = decodebin)\n\
  --output-format nv12|yuyv   Virtual camera format (default nv12)\n\
  --record PATH               Recording directory (recording off by default)\n\
  --record-format mkv|mp4     Recording container (default mkv)\n\
  --token TOKEN               Pre-shared token; default is random and printed\n\
  --max-bitrate KBPS          Bitrate cap advertised to the phone (0 = none)\n\
  --config PATH               Key=value config file applied before flags\n\
  --tui / --headless          Force the TUI on or off (default: TUI on a tty)\n\
  --stats-interval SECONDS    Headless stats period (default 1)\n\
  --log-level error|warn|info|debug\n\
                              Minimum log level (default info)\n\
  --log-file PATH             Mirror log lines to a file\n\
  --probe                     Check the V4L2 device and exit\n\
  --list-decoders             List decoder elements and exit\n\
  --help                      Show this text\n\
  --version                   Show the version\n\
\n\
Example:\n\
  android-cam-recv --listen 0.0.0.0:5000 --device /dev/video10 --tui\n",
        version = env!("CARGO_PKG_VERSION")
    )
}

/// Parses arguments into a [`CliAction`].
///
/// # Errors
///
/// Returns the first [`CliError`]; parsing stops at that argument.
pub fn parse(arguments: &[String]) -> Result<CliAction, CliError> {
    let mut config = Config::with_defaults();
    let mut probe_requested = false;
    let mut list_decoders_requested = false;
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        let (flag, inline_value) = match argument.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_string())),
            None => (argument.as_str(), None),
        };
        let next_value = |index: &mut usize| -> Option<String> {
            *index += 1;
            arguments.get(*index).cloned()
        };
        match flag {
            "--help" => return Ok(CliAction::ShowHelp),
            "--version" => return Ok(CliAction::ShowVersion),
            "--probe" => probe_requested = true,
            "--list-decoders" => list_decoders_requested = true,
            "--tui" => config.headless = false,
            "--headless" => config.headless = true,
            "--listen" | "--device" | "--width" | "--height" | "--fps" | "--codec"
            | "--decoder" | "--output-format" | "--record" | "--record-format" | "--token"
            | "--max-bitrate" | "--stats-interval" | "--log-level" | "--log-file"
            | "--config" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => next_value(&mut index).ok_or_else(|| {
                        CliError::MissingValue(flag.to_string())
                    })?,
                };
                apply_flag(&mut config, flag, &value)?;
            }
            other => return Err(CliError::UnknownFlag(other.to_string())),
        }
        index += 1;
    }
    if probe_requested {
        return Ok(CliAction::ProbeDevice(config.device_path.clone()));
    }
    if list_decoders_requested {
        return Ok(CliAction::ListDecoders);
    }
    Ok(CliAction::Run(Box::new(config)))
}

/// Applies one `--flag value` pair to the configuration.
fn apply_flag(config: &mut Config, flag: &str, value: &str) -> Result<(), CliError> {
    let key = match flag {
        "--listen" => "listen",
        "--device" => "device",
        "--width" => "width",
        "--height" => "height",
        "--fps" => "fps",
        "--codec" => "codec",
        "--decoder" => "decoder",
        "--output-format" => "output-format",
        "--record" => "record",
        "--record-format" => "record-format",
        "--token" => "token",
        "--max-bitrate" => "max-bitrate",
        "--stats-interval" => "stats-interval",
        "--log-level" => "log-level",
        "--log-file" => "log-file",
        "--config" => "config",
        other => {
            return Err(CliError::UnknownFlag(other.to_string()));
        }
    };
    if flag == "--config" {
        let path = std::path::Path::new(value);
        return config
            .apply_config_file(path)
            .map_err(|error| config_error_to_cli(error, flag, value));
    }
    config
        .apply_key_value(key, value)
        .map_err(|error| config_error_to_cli(error, flag, value))?;
    config
        .validate()
        .map_err(|error| config_error_to_cli(error, flag, value))
}

fn config_error_to_cli(error: ConfigError, flag: &str, value: &str) -> CliError {
    CliError::InvalidValue {
        flag: flag.to_string(),
        value: format!("{value} ({error})"),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse, CliAction, CliError};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn no_arguments_runs_with_defaults() {
        let action = parse(&args(&[])).expect("defaults are valid");
        assert!(matches!(action, CliAction::Run(_)));
    }

    #[test]
    fn help_and_version_short_circuit() {
        assert!(matches!(parse(&args(&["--help"])), Ok(CliAction::ShowHelp)));
        assert!(matches!(
            parse(&args(&["--version"])),
            Ok(CliAction::ShowVersion)
        ));
    }

    #[test]
    fn attached_and_detached_values_both_work() {
        let attached = parse(&args(&["--fps=60"])).expect("attached value parses");
        let detached = parse(&args(&["--fps", "60"])).expect("detached value parses");
        match (attached, detached) {
            (CliAction::Run(a), CliAction::Run(b)) => {
                assert_eq!(a.fps, 60);
                assert_eq!(b.fps, 60);
            }
            _ => panic!("both parses should produce Run"),
        }
    }

    #[test]
    fn unknown_flag_is_reported() {
        assert_eq!(
            parse(&args(&["--nonsense"])),
            Err(CliError::UnknownFlag("--nonsense".into()))
        );
    }

    #[test]
    fn missing_value_is_reported() {
        assert_eq!(
            parse(&args(&["--codec"])),
            Err(CliError::MissingValue("--codec".into()))
        );
    }

    #[test]
    fn invalid_value_is_reported_with_flag() {
        let error = parse(&args(&["--codec", "av1"])).expect_err("av1 is not a codec");
        assert_eq!(
            error,
            CliError::InvalidValue {
                flag: "--codec".into(),
                value: "av1".into()
            }
        );
    }

    #[test]
    fn probe_uses_the_device_flag() {
        let action = parse(&args(&["--device", "/dev/video42", "--probe"]))
            .expect("flags are valid");
        match action {
            CliAction::ProbeDevice(path) => {
                assert_eq!(path.to_string_lossy(), "/dev/video42");
            }
            _ => panic!("expected ProbeDevice"),
        }
    }

    #[test]
    fn headless_toggle_flag_works() {
        let action = parse(&args(&["--headless"])).expect("flag is known");
        match action {
            CliAction::Run(config) => assert!(config.headless),
            _ => panic!("expected Run"),
        }
    }

    #[test]
    fn list_decoders_action_parses() {
        assert!(matches!(
            parse(&args(&["--list-decoders"])),
            Ok(CliAction::ListDecoders)
        ));
    }
}
