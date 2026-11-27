//! The htop-style terminal UI.
//!
//! Redraws once per second from the published snapshot; never touches frame
//! buffers, pool slots, or sockets. Keyboard driven, no mouse, works over
//! SSH. `q` quits, `l` cycles the log level, `r` toggles recording, `s`
//! resets counters, `d` flips a detail flag for future panes, and `?`
//! shows help.

use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use crate::diag::metrics::Snapshot;
use crate::log::{LogEntry, LogLevel, Logger};
use crate::net::Receiver;
use crate::net::protocol::{CODEC_H264, CODEC_HEVC};

/// How long the input poll waits before the next redraw.
const REDRAW_INTERVAL: Duration = Duration::from_millis(1000);

/// Log lines shown in the bottom pane.
const LOG_LINES_SHOWN: usize = 6;

/// Runs the TUI until the user quits or a signal arrives.
///
/// # Panics
///
/// Panics only if the terminal backend itself fails; the process is a
/// foreground TUI at that point, and ratatui's restore hook has already
/// run via [`TerminalGuard`].
pub fn run_tui(receiver: &Receiver) {
    let mut guard = TerminalGuard::enter();
    let mut detail_enabled = false;
    loop {
        if receiver_shutting_down(receiver) {
            break;
        }
        let snapshot = receiver.snapshot();
        let mut log_entries = Vec::with_capacity(LOG_LINES_SHOWN);
        if let Some(logger) = Logger::global() {
            logger.tail(&mut log_entries, LOG_LINES_SHOWN);
        }
        guard
            .terminal
            .draw(|frame| draw_frame(frame, receiver, &snapshot, &log_entries, detail_enabled))
            .expect("the terminal accepts frames");
        match event::poll(REDRAW_INTERVAL) {
            Ok(true) => {
                if let Event::Key(key) = event::read().expect("crossterm delivers events") {
                    if handle_key(receiver, key, &mut detail_enabled) {
                        break;
                    }
                }
            }
            Ok(false) => {}
            Err(error) => {
                crate::log_error!("terminal event poll failed: {error}");
                break;
            }
        }
    }
}

fn receiver_shutting_down(receiver: &Receiver) -> bool {
    receiver.is_stopping() || crate::ffi::signal_shutdown_requested()
}

/// Handles one key press; returns `true` when the TUI should exit.
fn handle_key(receiver: &Receiver, key: KeyEvent, detail_enabled: &mut bool) -> bool {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return true;
    }
    match key.code {
        KeyCode::Char('q') => true,
        KeyCode::Char('l') => {
            if let Some(logger) = Logger::global() {
                logger.cycle_level_filter();
                let level = logger.level_filter();
                crate::log_info!("log level now {level:?}");
            }
            false
        }
        KeyCode::Char('r') => {
            let active = receiver.pipeline().public().recording;
            if !active && receiver.config().record_dir.is_none() {
                crate::log_warn!("recording is off: start with --record PATH");
            } else {
                receiver.pipeline().set_recording(!active);
            }
            false
        }
        KeyCode::Char('d') => {
            *detail_enabled = !*detail_enabled;
            false
        }
        KeyCode::Char('s') => {
            receiver.metrics().reset_counters();
            crate::log_info!("counters reset");
            false
        }
        KeyCode::Char('?') => {
            crate::log_info!(
                "keys: q quit, l log level, r record, s reset, d detail, ? help"
            );
            false
        }
        KeyCode::Char('p') => {
            crate::log_info!("stream pause is not implemented in v1");
            false
        }
        _ => false,
    }
}

/// One draw pass: header, two metric columns, logs, and a key hint line.
fn draw_frame(
    frame: &mut Frame<'_>,
    receiver: &Receiver,
    snapshot: &Snapshot,
    log_entries: &[LogEntry],
    detail_enabled: bool,
) {
    let _ = detail_enabled;
    let areas = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(10),
        Constraint::Length(LOG_LINES_SHOWN as u16 + 2),
        Constraint::Length(1),
    ])
    .split(frame.area());

    draw_header(frame, areas[0], receiver, snapshot);
    draw_columns(frame, areas[1], snapshot);
    draw_logs(frame, areas[2], log_entries);
    draw_hint_line(frame, areas[3]);
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, receiver: &Receiver, snapshot: &Snapshot) {
    let state_text = format!("{:?}", receiver.state().current());
    let stream_text = snapshot
        .stream_params
        .as_ref()
        .map_or_else(String::new, |params| {
            format!(
                "{}x{}@{} {}",
                params.width,
                params.height,
                params.fps,
                codec_name(params.codec)
            )
        });
    let record_text = if snapshot.record_active { "on" } else { "off" };
    let header_lines = vec![
        Line::from(vec![
            Span::styled(
                " android-cam-recv ",
                Style::default().fg(Color::Black).bg(Color::Cyan).bold(),
            ),
            Span::raw(format!(" {stream_text:<32} ")),
            Span::raw(format!("state {state_text:<12} ")),
            Span::raw(format!("record {record_text}")),
        ]),
        Line::from(vec![
            Span::raw(format!(
                "  bitrate {:>6} kbps   latency {:>4} ms   rtt {:>4} ms",
                snapshot.bitrate_kbps,
                snapshot.latency_ms_estimate,
                snapshot.rtt_ms
            )),
            Span::raw(format!(
                "   dropped {:>6} ({}/s)",
                snapshot.frames_dropped_total, snapshot.frames_dropped_second
            )),
        ]),
        Line::from(format!(
            "  fps recv {:>3}  decode {:>3}  sink {:>3}   sessions {}",
            snapshot.fps_receive, snapshot.fps_decode, snapshot.fps_sink, snapshot.session_count
        )),
    ];
    let block = Block::bordered().title("stream");
    frame.render_widget(Paragraph::new(header_lines).block(block), area);
}

fn draw_columns(frame: &mut Frame<'_>, area: Rect, snapshot: &Snapshot) {
    let columns = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let mut left_lines: Vec<Line<'_>> = Vec::with_capacity(snapshot.core_count + 4);
    for (core_index, percent) in snapshot
        .cpu_percent
        .iter()
        .take(snapshot.core_count)
        .enumerate()
    {
        left_lines.push(core_bar_line(core_index, *percent));
    }
    left_lines.push(Line::from(format!(
        " memory  {used:>5} MiB",
        used = snapshot.memory_used_mb
    )));
    let battery_text = snapshot
        .battery_percent
        .map_or_else(|| "n/a".into(), |percent| format!("{percent}%"))
        + &snapshot
            .battery_temp_c
            .map_or_else(String::new, |temp| format!(" {temp:.1}C"));
    left_lines.push(Line::from(format!(
        " battery {battery_text:<10}  power {}",
        if snapshot.power_ac { "AC" } else { "battery" }
    )));
    if let Some(thermal) = snapshot.thermal_max_c {
        left_lines.push(Line::from(format!(" thermal  {thermal:.1} C max",)));
    }
    let left_block = Block::bordered().title("cpu / power");
    frame.render_widget(Paragraph::new(left_lines).block(left_block), columns[0]);

    let queue_text = format!("{}/{}", snapshot.queue_depth, snapshot.queue_capacity);
    let right_lines = vec![
        Line::from(format!(" network rx  {:>8.1} Mbps", snapshot.net_rx_mbps)),
        Line::from(format!(" rtt         {:>4} ms", snapshot.rtt_ms)),
        Line::from(format!(" queue       {queue_text}")),
        Line::from(format!(
            " record      {:>8.1} Mbps  {}",
            snapshot.record_mbps,
            if snapshot.record_active { "on" } else { "off" }
        )),
        Line::from(format!(
            " free space  {}",
            snapshot
                .free_storage_gb
                .map_or_else(|| "n/a".into(), |gib| format!("{gib:.1} GiB"))
        )),
        Line::from(format!(
            " device      {}",
            receiver_device_text(receiver)
        )),
    ];
    let right_block = Block::bordered().title("network / sink");
    frame.render_widget(Paragraph::new(right_lines).block(right_block), columns[1]);
}

fn receiver_device_text(receiver: &Receiver) -> String {
    let device = receiver.config().device_path.to_string_lossy();
    let format = receiver.config().output_format.name();
    format!("{device} {format}")
}

fn draw_logs(frame: &mut Frame<'_>, area: Rect, log_entries: &[LogEntry]) {
    let lines: Vec<Line<'_>> = log_entries
        .iter()
        .map(|entry| {
            let clock = String::from_utf8_lossy(&entry.clock_text[..usize::from(entry.clock_text_bytes)]);
            let text = String::from_utf8_lossy(&entry.text[..usize::from(entry.text_bytes)]);
            let style = match entry.level {
                LogLevel::Error => Style::default().fg(Color::Red),
                LogLevel::Warn => Style::default().fg(Color::Yellow),
                LogLevel::Info => Style::default().fg(Color::Green),
                LogLevel::Debug => Style::default().fg(Color::DarkGray),
            };
            Line::from(vec![
                Span::raw(format!("{clock} ")),
                Span::styled(format!("{:<4}", entry.level.label()), style),
                Span::raw(format!(" {text}")),
            ])
        })
        .collect();
    let block = Block::bordered().title("logs");
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_hint_line(frame: &mut Frame<'_>, area: Rect) {
    let hint =
        "q quit  l log level  r record  s reset counters  d detail  ? help  Ctrl-C quit";
    frame.render_widget(Paragraph::new(hint.dark_gray()), area);
}

/// Renders one `coreNN [######    ]  NN%` line with threshold coloring.
fn core_bar_line(core_index: usize, percent: u32) -> Line<'static> {
    let percent = percent.min(100);
    let filled = (percent / 5) as usize; // 20 segments of 5% each
    let mut bar = String::with_capacity(20);
    for segment in 0..20 {
        bar.push(if segment < filled { '|' } else { ' ' });
    }
    let color = if percent < 60 {
        Color::Green
    } else if percent < 85 {
        Color::Yellow
    } else {
        Color::Red
    };
    Line::from(vec![
        Span::raw(format!(" core{core_index:<2}")),
        Span::styled(format!("[{bar}]"), Style::default().fg(color)),
        Span::raw(format!(" {percent:>3}%")),
    ])
}

fn codec_name(codec: u8) -> &'static str {
    match codec {
        CODEC_H264 => "h264",
        CODEC_HEVC => "h265",
        _ => "unknown",
    }
}

/// Owns the terminal state and always restores it.
struct TerminalGuard {
    terminal: ratatui::DefaultTerminal,
}

impl TerminalGuard {
    fn enter() -> Self {
        TerminalGuard {
            terminal: ratatui::init(),
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        ratatui::restore();
    }
}
