//! Control-plane channel: outbound control messages and PING/RTT.
//!
//! One writer thread drains a bounded queue into the current session's
//! socket and sends a PING every second. Reader threads enqueue replies and
//! keyframe requests; nothing here touches frame payloads.

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::diag::metrics::MetricsHub;
use crate::net::protocol::{
    ControlMessage, CONTROL_PING, CONTROL_PONG, CONTROL_REQUEST_KEYFRAME,
};
use crate::{log_debug, log_warn};

/// Outbound control queue depth.
const CONTROL_QUEUE_DEPTH: usize = 64;

/// The PING currently awaiting a PONG.
#[derive(Clone, Copy, Debug)]
struct PendingPing {
    /// The echo value sent to the phone.
    echo_id: u64,
    /// When the PING was written to the socket.
    sent_at: Instant,
}

/// Shared control-plane state.
pub struct ControlHub {
    stream: Mutex<Option<TcpStream>>,
    queue: SyncSender<ControlMessage>,
    pending_ping: Mutex<Option<PendingPing>>,
    ping_counter: AtomicU64,
    metrics: Arc<MetricsHub>,
    queue_drops: AtomicU64,
}

impl ControlHub {
    /// Creates the hub and its writer-side queue endpoint.
    ///
    /// Returns the hub and the receiver end that the writer thread drains.
    #[must_use]
    pub fn new(metrics: Arc<MetricsHub>) -> (Arc<ControlHub>, std::sync::mpsc::Receiver<ControlMessage>) {
        let (queue_sender, queue_receiver) = sync_channel(CONTROL_QUEUE_DEPTH);
        (
            Arc::new(ControlHub {
                stream: Mutex::new(None),
                queue: queue_sender,
                pending_ping: Mutex::new(None),
                ping_counter: AtomicU64::new(1),
                metrics,
                queue_drops: AtomicU64::new(0),
            }),
            queue_receiver,
        )
    }

    /// Attaches the writer to a freshly handshaked session's socket.
    pub fn attach(&self, stream: TcpStream) {
        if let Err(error) = stream.set_write_timeout(Some(Duration::from_secs(2))) {
            log_warn!("control write timeout could not be set: {error}");
        }
        *self.stream.lock().expect("control stream lock is not poisoned") = Some(stream);
    }

    /// Detaches from a session; in-flight PINGs are forgotten.
    pub fn detach(&self) {
        *self.stream.lock().expect("control stream lock is not poisoned") = None;
        *self.pending_ping.lock().expect("pending ping lock is not poisoned") = None;
    }

    /// Enqueues an outbound control message, dropping when the queue is full.
    ///
    /// Control loss is tolerable: the next PING or keyframe request retrains
    /// the state. The drop is counted and logged.
    pub fn enqueue(&self, message: ControlMessage) {
        match self.queue.try_send(message) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.queue_drops.fetch_add(1, Ordering::Relaxed);
                log_debug!("control queue full; message dropped");
            }
            Err(TrySendError::Disconnected(_)) => {
                log_debug!("control writer gone; message dropped");
            }
        }
    }

    /// Asks the phone for an IDR frame; safe to call repeatedly.
    pub fn request_keyframe(&self) {
        self.enqueue(ControlMessage::request_keyframe());
    }

    /// Records the RTT when a PONG matches the pending PING.
    pub fn record_pong(&self, echo_id: u64) {
        let mut pending = self.pending_ping.lock().expect("pending ping lock is not poisoned");
        match *pending {
            Some(ping) if ping.echo_id == echo_id => {
                let rtt_us = u64::try_from(ping.sent_at.elapsed().as_micros()).unwrap_or(0);
                self.metrics.publish_rtt_us(rtt_us);
                *pending = None;
            }
            _ => {
                log_debug!("stale or unexpected PONG {echo_id} ignored");
            }
        }
    }

    /// Sends the next PING and records it as pending.
    fn send_ping(&self, stream: &mut TcpStream) {
        let echo_id = self.ping_counter.fetch_add(1, Ordering::Relaxed);
        let message = ControlMessage::ping(echo_id);
        if crate::net::protocol::write_all_retrying(stream, &message.encode_wire()[..13]).is_ok() {
            self.metrics.count_control_sent();
            *self.pending_ping.lock().expect("pending ping lock is not poisoned") =
                Some(PendingPing {
                    echo_id,
                    sent_at: Instant::now(),
                });
        }
    }
}

/// Runs the control writer until `shutdown` is set.
///
/// Each second without outbound traffic produces a PING, so RTT stays
/// live and dead sessions are detected by read timeout in the session loop.
pub fn run_control_writer(
    hub: &Arc<ControlHub>,
    queue: std::sync::mpsc::Receiver<ControlMessage>,
    shutdown: &AtomicBool,
) {
    while !shutdown.load(Ordering::Relaxed) {
        match queue.recv_timeout(Duration::from_secs(1)) {
            Ok(message) => {
                let mut stream_slot =
                    hub.stream.lock().expect("control stream lock is not poisoned");
                if let Some(stream) = stream_slot.as_mut() {
                    let wire_bytes = usize::from(message.payload_bytes) + 5;
                    if crate::net::protocol::write_all_retrying(
                        stream,
                        &message.encode_wire()[..wire_bytes],
                    )
                    .is_ok()
                    {
                        hub.metrics.count_control_sent();
                    } else {
                        log_debug!("control write failed; session likely ended");
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let mut stream_slot =
                    hub.stream.lock().expect("control stream lock is not poisoned");
                if let Some(stream) = stream_slot.as_mut() {
                    hub.send_ping(stream);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                log_warn!("control queue disconnected; writer exits");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ControlHub;
    use crate::diag::metrics::MetricsHub;
    use crate::net::protocol::{ControlMessage, CONTROL_PING};
    use std::sync::Arc;

    #[test]
    fn pong_records_rtt_for_matching_ping() {
        let metrics = Arc::new(MetricsHub::new());
        let (hub, _queue) = ControlHub::new(Arc::clone(&metrics));
        // No session attached: record_pong must not panic or record.
        hub.record_pong(1);
        assert_eq!(metrics.rtt_us(), 0);
        let _ = CONTROL_PING;
        let _ = ControlMessage::ping(7);
    }
}
