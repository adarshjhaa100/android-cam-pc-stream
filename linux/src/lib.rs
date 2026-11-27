//! `android-cam-recv` — the Linux receiver for android-cam-pc-stream.
//!
//! The receiver listens on TCP, speaks the v1 wire protocol from
//! `docs/protocol.md`, feeds encoded phone-camera frames into a V4L2
//! loopback device through GStreamer, records them on request, and draws
//! htop-style diagnostics. TigerStyle constraints apply: fixed buffers and
//! bounded queues everywhere, no async runtime, no unbounded channels, and
//! a single `unsafe` module ([`ffi`]) with reviewed invariants.
//!
//! Module map:
//!
//! - [`cli`] / [`config`] — argument and file configuration.
//! - [`net`] — listener, session reader, control plane, [`net::Receiver`].
//! - [`net::protocol`] — the wire format shared with the Android sender.
//! - [`pipeline`] — the feeder thread and backends (null, GStreamer).
//! - [`frame_pool`] — the fixed encoded-frame pool.
//! - [`diag`] — metrics hub, 1 Hz sampler, and the TUI.
//! - [`state`] — the explicit receiver state machine.
//! - [`log`] / [`ring_buffer`] — bounded logging.
//! - [`record`] / [`v4l2`] / [`ffi`] — system boundaries.

#![deny(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::all)]
#![deny(clippy::pedantic)]

pub mod cli;
pub mod config;
pub mod diag;
pub mod ffi;
pub mod frame_pool;
pub mod log;
pub mod net;
pub mod pipeline;
pub mod record;
pub mod ring_buffer;
pub mod state;
pub mod time_util;
pub mod v4l2;
