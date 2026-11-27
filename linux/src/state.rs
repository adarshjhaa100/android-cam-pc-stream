//! The receiver's explicit state machine.
//!
//! Every transition is declared in [`ReceiverState::can_transition_to`].
//! A valid transition is a controlled move with entry and exit actions in
//! the caller; an invalid transition is a programmer error and aborts, per
//! the design document: invalid transitions assert, they never continue.

use std::sync::Mutex;

/// Receiver states, matching design document section 4.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiverState {
    /// Constructed, nothing started.
    Start,
    /// Listening for a phone connection.
    Listen,
    /// A TCP connection exists and the HELLO is being validated.
    Handshake,
    /// A validated session is pushing frames.
    Streaming,
    /// The pipeline is being rebuilt for new caps; frames are dropped.
    Reconfiguring,
    /// Shutting down; no new sessions are accepted.
    Shutdown,
}

impl ReceiverState {
    /// Returns whether the move from `self` to `target` is legal.
    #[must_use]
    pub fn can_transition_to(self, target: ReceiverState) -> bool {
        use ReceiverState::{
            Handshake, Listen, Reconfiguring, Shutdown, Start, Streaming,
        };
        matches!(
            (self, target),
            (Start, Listen)
                | (Start, Shutdown)
                | (Listen, Handshake)
                | (Listen, Shutdown)
                | (Handshake, Listen)
                | (Handshake, Streaming)
                | (Handshake, Shutdown)
                | (Streaming, Reconfiguring)
                | (Streaming, Listen)
                | (Streaming, Shutdown)
                | (Reconfiguring, Streaming)
                | (Reconfiguring, Listen)
                | (Reconfiguring, Shutdown)
        )
    }
}

/// Thread-shared state cell.
///
/// Recording is a substate flag, not a state: it lives in the pipeline and
/// the metrics hub, because it never changes the legal connection moves.
#[derive(Debug, Default)]
pub struct StateCell {
    state: Mutex<ReceiverState>,
}

impl StateCell {
    /// Creates a cell in the [`ReceiverState::Start`] state.
    #[must_use]
    pub fn new() -> Self {
        StateCell {
            state: Mutex::new(ReceiverState::Start),
        }
    }

    /// Returns the current state.
    #[must_use]
    pub fn current(&self) -> ReceiverState {
        *self.state.lock().expect("state lock is not poisoned")
    }

    /// Moves the cell to `target`.
    ///
    /// # Panics
    ///
    /// Panics on an illegal transition. Illegal moves come from the caller's
    /// code, never from the network, so a panic is the designed behavior.
    pub fn transition(&self, target: ReceiverState) {
        let mut state = self.state.lock().expect("state lock is not poisoned");
        assert!(
            state.can_transition_to(target),
            "invalid transition {state:?} -> {target:?}"
        );
        *state = target;
    }

    /// Moves to `target` only when the move is legal from the current state.
    ///
    /// Operational code uses this when the current state legitimately varies:
    /// for example a disconnect can arrive while streaming or while
    /// reconfiguring, and both legally fall back to listen.
    pub fn transition_if_legal(&self, target: ReceiverState) {
        let mut state = self.state.lock().expect("state lock is not poisoned");
        if state.can_transition_to(target) {
            *state = target;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ReceiverState, StateCell};

    #[test]
    fn start_moves_to_listen() {
        assert!(ReceiverState::Start.can_transition_to(ReceiverState::Listen));
    }

    #[test]
    fn happy_path_reaches_streaming() {
        let cell = StateCell::new();
        cell.transition(ReceiverState::Listen);
        cell.transition(ReceiverState::Handshake);
        cell.transition(ReceiverState::Streaming);
        cell.transition(ReceiverState::Reconfiguring);
        cell.transition(ReceiverState::Streaming);
        cell.transition(ReceiverState::Shutdown);
    }

    #[test]
    fn disconnect_returns_to_listen_from_either_state() {
        let cell = StateCell::new();
        cell.transition(ReceiverState::Listen);
        cell.transition(ReceiverState::Handshake);
        cell.transition(ReceiverState::Streaming);
        cell.transition_if_legal(ReceiverState::Listen);
        assert_eq!(cell.current(), ReceiverState::Listen);

        let full = StateCell::new();
        full.transition(ReceiverState::Listen);
        full.transition(ReceiverState::Handshake);
        full.transition(ReceiverState::Streaming);
        full.transition(ReceiverState::Reconfiguring);
        full.transition_if_legal(ReceiverState::Listen);
        assert_eq!(full.current(), ReceiverState::Listen);
    }

    #[test]
    #[should_panic(expected = "invalid transition")]
    fn illegal_transition_panics() {
        let cell = StateCell::new();
        cell.transition(ReceiverState::Streaming);
    }

    #[test]
    fn start_to_handshake_is_rejected() {
        assert!(!ReceiverState::Start.can_transition_to(ReceiverState::Handshake));
    }
}
