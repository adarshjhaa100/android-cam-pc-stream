//! Bounded logging with fixed-size lines.
//!
//! All logging is control-plane: the data path counts into atomics and never
//! formats or logs. Lines are formatted into a staging ring, then copied into
//! a fixed-capacity entry ring; nothing grows at runtime. Entries are
//! mirrored to stderr and, when configured, to a file.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

use crate::ring_buffer::{ByteRing, RingLineWriter};
use crate::time_util::{civil_from_epoch_millis, epoch_millis_now, format_clock};

/// Log severity levels, ordered from most to least severe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// Errors that stop or degrade a session.
    Error = 0,
    /// Recovered problems worth surfacing in diagnostics.
    Warn = 1,
    /// Normal operation milestones.
    Info = 2,
    /// High-frequency detail, usually disabled.
    Debug = 3,
}

impl LogLevel {
    /// Parses a level name used by `--log-level` and config files.
    ///
    /// # Errors
    ///
    /// Returns [`Err`] for any name outside the four known levels.
    pub fn parse(text: &str) -> Result<Self, LogError> {
        match text {
            "error" => Ok(LogLevel::Error),
            "warn" => Ok(LogLevel::Warn),
            "info" => Ok(LogLevel::Info),
            "debug" => Ok(LogLevel::Debug),
            _ => Err(LogError::UnknownLevel),
        }
    }

    /// Returns the fixed-width label used in log lines and the TUI.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            LogLevel::Error => "ERRO",
            LogLevel::Warn => "WARN",
            LogLevel::Info => "INFO",
            LogLevel::Debug => "DBUG",
        }
    }
}

/// One stored log line.
#[derive(Clone, Copy, Debug)]
pub struct LogEntry {
    /// Severity of the line.
    pub level: LogLevel,
    /// Wall-clock stamp, `HH:MM:SS.mmm` UTC.
    pub clock_text: [u8; 12],
    /// Length in bytes of `clock_text`.
    pub clock_text_bytes: u8,
    /// Length in bytes of `text`.
    pub text_bytes: u16,
    /// The formatted message, zero-padded.
    pub text: [u8; LOG_LINE_BYTES_MAX],
}

/// Maximum bytes of message text per entry.
pub const LOG_LINE_BYTES_MAX: usize = 240;

/// Maximum entries in the ring; the oldest line is overwritten first.
pub const LOG_LINES_MAX: usize = 4096;

/// Failures inside the logger itself.
#[derive(Debug, PartialEq, Eq)]
pub enum LogError {
    /// The level name was not one of `error`, `warn`, `info`, `debug`.
    UnknownLevel,
    /// The mirror file could not be opened for appending.
    FileOpenFailed,
}

struct LogInner {
    entries: Vec<LogEntry>,
    next_index: usize,
    file: Option<std::fs::File>,
}

/// The process-wide logger.
///
/// `level_filter` is the minimum severity kept in the ring; it can be changed
/// at runtime by the TUI without stopping the sampler or receiver.
pub struct Logger {
    inner: Mutex<LogInner>,
    level_filter: AtomicU8,
}

static LOGGER: Mutex<Option<&'static Logger>> = Mutex::new(None);

impl Logger {
    /// Creates a logger that mirrors to `file_path` when given.
    ///
    /// # Errors
    ///
    /// Returns [`LogError::FileOpenFailed`] when a mirror file was requested
    /// but could not be opened; the caller decides whether that is fatal.
    pub fn new(
        file_path: Option<&std::path::Path>,
        level_filter: LogLevel,
    ) -> Result<&'static Self, LogError> {
        let file = match file_path {
            Some(path) => OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|_| LogError::FileOpenFailed)
                .map(Some)?,
            None => None,
        };
        let logger = Box::leak(Box::new(Logger {
            inner: Mutex::new(LogInner {
                entries: Vec::with_capacity(LOG_LINES_MAX),
                next_index: 0,
                file,
            }),
            level_filter: AtomicU8::new(level_filter as u8),
        }));
        let mut global = LOGGER.lock().expect("global logger lock is not poisoned");
        debug_assert!(global.is_none(), "logger is created exactly once");
        *global = Some(logger);
        Ok(logger)
    }

    /// Returns the global logger, when it has been created.
    #[must_use]
    pub fn global() -> Option<&'static Logger> {
        *LOGGER.lock().expect("global logger lock is not poisoned")
    }

    /// Changes the minimum kept level at runtime.
    pub fn set_level_filter(&self, level: LogLevel) {
        self.level_filter.store(level as u8, Ordering::Relaxed);
    }

    /// Returns the current minimum kept level.
    #[must_use]
    pub fn level_filter(&self) -> LogLevel {
        match self.level_filter.load(Ordering::Relaxed) {
            0 => LogLevel::Error,
            1 => LogLevel::Warn,
            2 => LogLevel::Info,
            _ => LogLevel::Debug,
        }
    }

    /// Cycles the level filter `debug -> error -> warn -> info -> debug`.
    pub fn cycle_level_filter(&self) {
        let next = match self.level_filter() {
            LogLevel::Error => LogLevel::Warn,
            LogLevel::Warn => LogLevel::Info,
            LogLevel::Info => LogLevel::Debug,
            LogLevel::Debug => LogLevel::Error,
        };
        self.set_level_filter(next);
    }

    /// Stores one formatted line if `level` passes the filter.
    pub fn log(&self, level: LogLevel, message: &std::fmt::Arguments<'_>) {
        if level > self.level_filter() {
            return;
        }
        let staging: ByteRing<1024> = ByteRing::new();
        {
            let mut writer = RingLineWriter::new(&staging);
            let _ = std::fmt::write(&mut writer, *message);
        }
        let mut line = [0u8; 512];
        let line_bytes = staging.pop(&mut line);
        let mut inner = self.inner.lock().expect("logger lock is not poisoned");
        write_mirror(&mut inner, level, &line[..line_bytes]);
        store_entry(&mut inner, level, &line[..line_bytes]);
    }

    /// Copies the newest `count` entries, oldest first, into `out`.
    ///
    /// Returns the number of entries copied; `out` is never grown.
    pub fn tail(&self, out: &mut Vec<LogEntry>, count: usize) -> usize {
        let inner = self.inner.lock().expect("logger lock is not poisoned");
        let stored = inner.entries.len();
        let take = stored.min(count);
        let first = (inner.next_index + stored - take) % stored.max(1);
        for offset in 0..take {
            out.push(inner.entries[(first + offset) % stored.max(1)]);
        }
        take
    }

    /// Returns the number of retained lines, for the diagnostics snapshot.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        let inner = self.inner.lock().expect("logger lock is not poisoned");
        u32::try_from(inner.entries.len()).unwrap_or(u32::MAX)
    }
}

fn write_mirror(inner: &mut LogInner, level: LogLevel, line: &[u8]) {
    let stamp = epoch_millis_now().unwrap_or_default();
    let clock = format_clock(&civil_from_epoch_millis(stamp));
    let text = String::from_utf8_lossy(line);
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{clock} {level} {text}", level = level.label());
    if let Some(file) = inner.file.as_mut() {
        let _ = writeln!(file, "{clock} {level} {text}", level = level.label());
        let _ = file.flush();
    }
}

fn store_entry(inner: &mut LogInner, level: LogLevel, line: &[u8]) {
    let take = line.len().min(LOG_LINE_BYTES_MAX);
    let mut entry = LogEntry {
        level,
        clock_text: [0; 12],
        clock_text_bytes: 0,
        text: [0; LOG_LINE_BYTES_MAX],
        text_bytes: take as u16,
    };
    let stamp = epoch_millis_now().unwrap_or_default();
    let clock = format_clock(&civil_from_epoch_millis(stamp));
    let clock_take = clock.len().min(entry.clock_text.len());
    entry.clock_text[..clock_take].copy_from_slice(&clock.as_bytes()[..clock_take]);
    entry.clock_text_bytes = clock_take as u8;
    entry.text[..take].copy_from_slice(&line[..take]);
    // While the ring is not full, entries land in order and next_index stays
    // zero; only the full ring needs the overwrite cursor.
    if inner.entries.len() < LOG_LINES_MAX {
        inner.entries.push(entry);
    } else {
        debug_assert!(inner.next_index < LOG_LINES_MAX, "ring index within bounds");
        inner.entries[inner.next_index] = entry;
        inner.next_index = (inner.next_index + 1) % LOG_LINES_MAX;
    }
}

/// Logs at [`LogLevel::Error`] through the global logger, if present.
#[macro_export]
macro_rules! log_error {
    ($($argument:tt)*) => {
        if let Some(logger) = $crate::log::Logger::global() {
            logger.log($crate::log::LogLevel::Error, &format_args!($($argument)*));
        }
    };
}

/// Logs at [`LogLevel::Warn`] through the global logger, if present.
#[macro_export]
macro_rules! log_warn {
    ($($argument:tt)*) => {
        if let Some(logger) = $crate::log::Logger::global() {
            logger.log($crate::log::LogLevel::Warn, &format_args!($($argument)*));
        }
    };
}

/// Logs at [`LogLevel::Info`] through the global logger, if present.
#[macro_export]
macro_rules! log_info {
    ($($argument:tt)*) => {
        if let Some(logger) = $crate::log::Logger::global() {
            logger.log($crate::log::LogLevel::Info, &format_args!($($argument)*));
        }
    };
}

/// Logs at [`LogLevel::Debug`] through the global logger, if present.
#[macro_export]
macro_rules! log_debug {
    ($($argument:tt)*) => {
        if let Some(logger) = $crate::log::Logger::global() {
            logger.log($crate::log::LogLevel::Debug, &format_args!($($argument)*));
        }
    };
}
