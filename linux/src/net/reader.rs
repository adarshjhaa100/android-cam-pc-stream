//! The accept loop and per-session reader.
//!
//! One thread accepts, handshakes, and reads a single session at a time,
//! which is the v1 guarantee: one phone. Frames are copied once from the
//! socket into pool slots and pushed to the pipeline; control messages are
//! dispatched to the control hub and pipeline. Every read is bounded by
//! timeouts so the loop notices shutdown and dead sessions within a second.

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::config::Config;
use crate::diag::metrics::MetricsHub;
use crate::frame_pool::{FrameHandle, FrameMeta, FramePoolArc, FramePoolError};
use crate::log::Logger;
use crate::net::control::ControlHub;
use crate::net::protocol::{
    self, ControlMessage, FrameHeader, Hello, HelloAck, ProtocolError, StreamParams,
    ACK_BAD_TOKEN, ACK_OK, ACK_UNSUPPORTED_CODEC, CONTROL_BYTES_MAX, CONTROL_ERROR,
    CONTROL_PING, CONTROL_PONG, CONTROL_STATS, CONTROL_STREAM_CONFIG, FRAME_BYTES_MAX,
    HELLO_BYTES, STREAM_KIND_CONTROL, STREAM_KIND_FRAME,
};
use crate::pipeline::{PipelineCommand, PipelineHandle};
use crate::state::{ReceiverState, StateCell};
use crate::{log_debug, log_error, log_info, log_warn};

/// How long the receiver waits for the HELLO after a connection.
const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Session read granularity; the loop re-checks shutdown at this pace.
const SESSION_READ_TIMEOUT: Duration = Duration::from_secs(1);

/// A session is closed after this many idle seconds at a message boundary.
const IDLE_SECONDS_MAX: u32 = 10;

/// Everything the session loop needs, shared once per process.
pub struct ReceiverShared {
    /// Validated receiver configuration.
    pub config: Config,
    /// The explicit receiver state machine.
    pub state: Arc<StateCell>,
    /// Counters for diagnostics.
    pub metrics: Arc<MetricsHub>,
    /// The encoded-frame pool.
    pub pool: FramePoolArc,
    /// Command channel into the pipeline feeder.
    pub pipeline: PipelineHandle,
    /// Outbound control hub.
    pub control: Arc<ControlHub>,
    /// Process logger.
    pub logger: &'static Logger,
    /// Set by the main loop to stop the accept and session loops.
    pub shutdown: Arc<AtomicBool>,
}

/// Compares two fixed tokens in constant time.
fn tokens_equal(left: &[u8; 32], right: &[u8; 32]) -> bool {
    let mut difference = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right.iter()) {
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

/// Runs the accept loop until `shutdown` is set.
pub fn run_accept_loop(shared: Arc<ReceiverShared>, listener: TcpListener) {
    shared.state.transition(ReceiverState::Listen);
    log_info!("listening on {}", shared.config.listen_addr);
    if listener.set_nonblocking(true).is_err() {
        log_error!("could not switch the listener to non-blocking");
        return;
    }
    while !shared.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, peer)) => {
                log_info!("connection from {peer}");
                run_session(&shared, stream);
                if shared.shutdown.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => {
                log_error!("accept failed: {error}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    shared.state.transition_if_legal(ReceiverState::Shutdown);
}

/// Handshakes and reads one session to its end, then returns to listen.
fn run_session(shared: &Arc<ReceiverShared>, mut stream: TcpStream) {
    shared.state.transition(ReceiverState::Handshake);
    if let Err(error) = handshake_session(shared, &mut stream) {
        log_warn!("handshake rejected: {error:?}");
        shared.state.transition_if_legal(ReceiverState::Listen);
        return;
    }
    shared.state.transition(ReceiverState::Streaming);
    shared.metrics.count_session();
    match stream_session(shared, &mut stream) {
        SessionEnd::PeerClosed => log_info!("session ended by the phone"),
        SessionEnd::Protocol(error) => log_warn!("session ended: {error:?}"),
        SessionEnd::Shutdown => log_info!("session ended by shutdown"),
    }
    shared.control.detach();
    shared.state.transition_if_legal(ReceiverState::Listen);
}

/// Reads and validates the HELLO, then sends the accepting HELLO_ACK.
fn handshake_session(
    shared: &Arc<ReceiverShared>,
    stream: &mut TcpStream,
) -> Result<(), ProtocolError> {
    stream
        .set_nonblocking(false)
        .map_err(|error| ProtocolError::Io(error.to_string()))?;
    stream
        .set_read_timeout(Some(HANDSHAKE_READ_TIMEOUT))
        .map_err(|error| ProtocolError::Io(error.to_string()))?;
    let mut hello_bytes = [0u8; HELLO_BYTES];
    protocol::read_exact_or_timeout(stream, &mut hello_bytes)?;
    let hello = Hello::decode(&hello_bytes)?;
    log_info!(
        "hello from {} codec {} {}x{}@{} rotation {}",
        String::from_utf8_lossy(trim_zero_padding(&hello.device_name)),
        hello.codec,
        hello.width,
        hello.height,
        hello.fps,
        hello.rotation
    );
    if !tokens_equal(&hello.token, &shared.config.token) {
        send_ack(stream, &hello, ACK_BAD_TOKEN, "token mismatch")?;
        return Err(ProtocolError::BadValue("token"));
    }
    if !shared.config.codec_accepts(hello.codec) {
        send_ack(
            stream,
            &hello,
            ACK_UNSUPPORTED_CODEC,
            "receiver configured for a different codec",
        )?;
        return Err(ProtocolError::BadValue("codec"));
    }
    let acknowledge = HelloAck {
        session_id: hello.session_id,
        width: hello.width,
        height: hello.height,
        fps: hello.fps,
        codec: hello.codec,
        max_bitrate_kbps: shared.config.max_bitrate_kbps,
        output_flags: 0,
        error_code: ACK_OK,
        error_message: [0; 64],
    };
    protocol::write_all_retrying(stream, &acknowledge.encode())?;
    let writer_stream = stream
        .try_clone()
        .map_err(|error| ProtocolError::Io(error.to_string()))?;
    shared.control.attach(writer_stream);
    shared.pipeline.send(PipelineCommand::Configure(StreamParams::from_hello(
        &hello,
    )));
    // The protocol requires SPS/PPS plus a keyframe after connect; asking
    // again is free and covers phones that forgot.
    shared.control.request_keyframe();
    Ok(())
}

/// Sends a rejecting HELLO_ACK for a specific error code.
fn send_ack(
    stream: &mut TcpStream,
    hello: &Hello,
    error_code: u16,
    message: &str,
) -> Result<(), ProtocolError> {
    let mut error_message = [0u8; 64];
    let take = message.len().min(error_message.len());
    error_message[..take].copy_from_slice(&message.as_bytes()[..take]);
    let acknowledge = HelloAck {
        session_id: hello.session_id,
        width: hello.width,
        height: hello.height,
        fps: hello.fps,
        codec: hello.codec,
        max_bitrate_kbps: 0,
        output_flags: 0,
        error_code,
        error_message,
    };
    protocol::write_all_retrying(stream, &acknowledge.encode())
}

/// Why a session ended.
enum SessionEnd {
    /// The phone closed the connection.
    PeerClosed,
    /// The protocol or the socket failed.
    Protocol(ProtocolError),
    /// The receiver is shutting down.
    Shutdown,
}

/// Reads one streaming session until it ends.
///
/// Any timeout in the middle of a message ends the session, because the
/// stream position can no longer be trusted; idleness only counts at
/// message boundaries.
fn stream_session(shared: &Arc<ReceiverShared>, stream: &mut TcpStream) -> SessionEnd {
    if let Err(error) = stream.set_read_timeout(Some(SESSION_READ_TIMEOUT)) {
        return SessionEnd::Protocol(ProtocolError::Io(error.to_string()));
    }
    let mut idle_seconds = 0u32;
    loop {
        if shared.shutdown.load(Ordering::Relaxed) {
            return SessionEnd::Shutdown;
        }
        let mut kind_byte = [0u8; 1];
        match protocol::read_exact_or_timeout(stream, &mut kind_byte) {
            Ok(()) => {}
            Err(ProtocolError::Timeout) => {
                idle_seconds += 1;
                if idle_seconds >= IDLE_SECONDS_MAX {
                    return SessionEnd::Protocol(ProtocolError::Timeout);
                }
                continue;
            }
            Err(ProtocolError::Truncated) => return SessionEnd::PeerClosed,
            Err(error) => return SessionEnd::Protocol(error),
        }
        idle_seconds = 0;
        let message_result = match kind_byte[0] {
            STREAM_KIND_FRAME => read_frame_message(shared, stream),
            STREAM_KIND_CONTROL => read_control_message(shared, stream),
            other => Err(ProtocolError::BadKind(other)),
        };
        match message_result {
            Ok(()) => {}
            Err(error) => return SessionEnd::Protocol(error),
        }
    }
}

/// Reads one frame and hands it to the pipeline.
fn read_frame_message(
    shared: &Arc<ReceiverShared>,
    stream: &mut TcpStream,
) -> Result<(), ProtocolError> {
    let mut header_bytes = [0u8; protocol::FRAME_HEADER_BYTES];
    protocol::read_exact_or_timeout(stream, &mut header_bytes)?;
    let header = FrameHeader::decode(&header_bytes)?;
    let wire_bytes = u64::from(header.frame_bytes) + protocol::FRAME_HEADER_BYTES as u64 + 1;
    shared.metrics.count_frame_received(wire_bytes);
    if header.flags & crate::frame_pool::FRAME_FLAG_KEYFRAME != 0 {
        shared.metrics.count_keyframe();
    }
    let meta = FrameMeta {
        frame_bytes: header.frame_bytes,
        pts_us: header.pts_us,
        flags: header.flags,
    };
    let frame = match FramePool::acquire(&shared.pool, meta) {
        Ok(frame) => frame,
        Err(FramePoolError::Exhausted | FramePoolError::FrameTooLarge(_)) => {
            shared.metrics.count_frame_dropped();
            log_warn!(
                "frame pool exhausted; dropping {} bytes and requesting a keyframe",
                header.frame_bytes
            );
            shared.control.request_keyframe();
            return drain_frame_bytes(stream, header.frame_bytes);
        }
    };
    read_frame_payload(shared, stream, frame)
}

/// Discards `frame_bytes` from the stream without storing them.
///
/// Used when a frame cannot be pooled: the socket must still be drained to
/// the next message boundary or the session desynchronizes. A read timeout
/// aborts the drain, which ends the session.
fn drain_frame_bytes(
    stream: &mut TcpStream,
    frame_bytes: u32,
) -> Result<(), ProtocolError> {
    let mut scratch = [0u8; 64 * 1024];
    let mut remaining = u64::from(frame_bytes);
    while remaining > 0 {
        let take = remaining.min(scratch.len() as u64) as usize;
        match stream.read(&mut scratch[..take]) {
            Ok(0) => return Err(ProtocolError::Truncated),
            Ok(read_bytes) => remaining -= read_bytes as u64,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ProtocolError::from(error)),
        }
    }
    Ok(())
}

/// Reads the frame payload into its pool slot and queues it.
fn read_frame_payload(
    shared: &Arc<ReceiverShared>,
    stream: &mut TcpStream,
    mut frame: FrameHandle,
) -> Result<(), ProtocolError> {
    let payload_bytes = usize::try_from(frame.meta.frame_bytes).expect("u32 fits usize");
    debug_assert!(
        payload_bytes <= FRAME_BYTES_MAX as usize,
        "the frame header was validated"
    );
    let read_result = FramePool::with_bytes_mut(&shared.pool, &frame, |slot| {
        protocol::read_exact_or_timeout(stream, &mut slot[..payload_bytes])
    });
    if let Err(error) = read_result {
        // The handle drops on return, releasing its pool slot; the stream
        // position is now unusable, so the caller closes the session.
        shared.metrics.count_frame_dropped();
        return Err(error);
    }
    shared.metrics.frame_queued();
    match shared.pipeline.try_send_frame(frame) {
        Ok(()) => Ok(()),
        Err(crate::pipeline::TrySendFrameError::QueueFull(dropped)) => {
            drop(dropped);
            shared.metrics.frame_dequeued();
            shared.metrics.count_frame_dropped();
            log_warn!("pipeline queue full; frame dropped, keyframe requested");
            shared.control.request_keyframe();
            Ok(())
        }
        Err(crate::pipeline::TrySendFrameError::Gone(dropped)) => {
            drop(dropped);
            shared.metrics.frame_dequeued();
            log_error!("pipeline feeder is gone; ending session");
            Err(ProtocolError::Io("pipeline feeder exited".into()))
        }
    }
}

/// Reads one control message and dispatches it.
fn read_control_message(
    shared: &Arc<ReceiverShared>,
    stream: &mut TcpStream,
) -> Result<(), ProtocolError> {
    let mut header_bytes = [0u8; protocol::CONTROL_HEADER_BYTES];
    protocol::read_exact_or_timeout(stream, &mut header_bytes)?;
    let control_type = u16::from_le_bytes([header_bytes[0], header_bytes[1]]);
    let payload_bytes = u16::from_le_bytes([header_bytes[2], header_bytes[3]]) as usize;
    if payload_bytes + protocol::CONTROL_HEADER_BYTES + 1 > CONTROL_BYTES_MAX {
        return Err(ProtocolError::TooLarge {
            what: "control message",
            size_bytes: payload_bytes as u64,
        });
    }
    let mut payload = [0u8; protocol::CONTROL_PAYLOAD_BYTES_MAX];
    protocol::read_exact_or_timeout(stream, &mut payload[..payload_bytes])?;
    shared.metrics.count_control_received();
    let message = ControlMessage::decode(control_type, payload_bytes, &payload[..payload_bytes])?;
    dispatch_control(shared, &message);
    Ok(())
}

/// Applies one decoded control message to the receiver state.
fn dispatch_control(shared: &Arc<ReceiverShared>, message: &ControlMessage) {
    match message.control_type {
        CONTROL_PONG => {
            let echo_bytes: [u8; 8] = message.payload[..8].try_into().expect("8 bytes exist");
            shared.control.record_pong(u64::from_le_bytes(echo_bytes));
        }
        CONTROL_STREAM_CONFIG => match StreamParams::from_stream_config(message) {
            Ok(params) => {
                log_info!(
                    "stream reconfigured to {}x{}@{} codec {}",
                    params.width,
                    params.height,
                    params.fps,
                    params.codec
                );
                shared.pipeline.send(PipelineCommand::Configure(params));
                shared.control.request_keyframe();
            }
            Err(error) => log_warn!("malformed STREAM_CONFIG ignored: {error:?}"),
        },
        CONTROL_STATS => log_debug!(
            "phone stats: {}",
            String::from_utf8_lossy(trim_zero_padding(&message.payload))
        ),
        CONTROL_ERROR => {
            let severity = message.payload[0];
            let text = String::from_utf8_lossy(trim_zero_padding(&message.payload[3..]));
            if severity == 2 {
                log_error!("phone fatal error: {text}");
            } else {
                log_warn!("phone error: {text}");
            }
        }
        CONTROL_PING => {
            // Tolerant reply: the phone should not send PING in v1, but a
            // correct PONG costs nothing.
            if usize::from(message.payload_bytes) == 8 {
                let echo_bytes: [u8; 8] = message.payload[..8].try_into().expect("8 bytes exist");
                shared.control.enqueue(ControlMessage::pong(u64::from_le_bytes(echo_bytes)));
            }
        }
        other => log_debug!("ignoring control type {other}"),
    }
}

/// Returns the bytes before the first NUL, for display only.
fn trim_zero_padding(bytes: &[u8]) -> &[u8] {
    let used = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    &bytes[..used]
}

#[cfg(test)]
mod tests {
    use super::{tokens_equal, trim_zero_padding};

    #[test]
    fn token_comparison_is_exact() {
        let mut left = [0u8; 32];
        left[..6].copy_from_slice(b"secret");
        let mut right = [0u8; 32];
        right[..6].copy_from_slice(b"secret");
        assert!(tokens_equal(&left, &right));
        right[31] = 1;
        assert!(!tokens_equal(&left, &right));
    }

    #[test]
    fn padding_trim_is_display_safe() {
        let mut bytes = [0u8; 32];
        bytes[..4].copy_from_slice(b"note");
        assert_eq!(trim_zero_padding(&bytes), b"note");
        assert_eq!(trim_zero_padding(&[]), b"");
    }
}
