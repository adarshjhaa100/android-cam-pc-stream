//! Wire protocol serialization and parsing.
//!
//! Field-by-field encoding per `docs/protocol.md`. Nothing here casts bytes
//! to structs, nothing allocates in the frame path, and every length is
//! checked before it is used. Malformed input is an operational error that
//! closes the connection; it never panics.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;

/// Magic bytes on the wire are `PCAM`; little-endian value.
pub const MAGIC_U32: u32 = 0x4D41_4350;

/// Wire protocol version.
pub const VERSION: u16 = 1;

/// Handshake message type, phone to receiver.
pub const MESSAGE_TYPE_HELLO: u16 = 1;

/// Handshake acknowledgment type, receiver to phone.
pub const MESSAGE_TYPE_HELLO_ACK: u16 = 2;

/// Stream kind byte: data frame.
pub const STREAM_KIND_FRAME: u8 = 1;

/// Stream kind byte: control message.
pub const STREAM_KIND_CONTROL: u8 = 2;

/// Codec value for H.264.
pub const CODEC_H264: u8 = 1;

/// Codec value for HEVC.
pub const CODEC_HEVC: u8 = 2;

/// Handshake flag: the sender is recording locally.
pub const HELLO_FLAG_RECORDING: u32 = 1;

/// Handshake flag: the sender diagnostics overlay is on.
pub const HELLO_FLAG_DIAGNOSTICS: u32 = 2;

/// Encoded frame size limit, 16 MiB.
pub const FRAME_BYTES_MAX: u32 = 16 * 1024 * 1024;

/// Control payload size limit.
pub const CONTROL_PAYLOAD_BYTES_MAX: usize = 4092;

/// Whole control message size limit, kind byte through payload.
pub const CONTROL_BYTES_MAX: usize = 4096;

/// Pre-shared token size.
pub const TOKEN_BYTES: usize = 32;

/// Device name size.
pub const DEVICE_NAME_BYTES: usize = 32;

/// HELLO message size on the wire.
pub const HELLO_BYTES: usize = 91;

/// HELLO_ACK message size on the wire.
pub const HELLO_ACK_BYTES: usize = 96;

/// Data frame header size after the kind byte.
pub const FRAME_HEADER_BYTES: usize = 20;

/// Control header size after the kind byte.
pub const CONTROL_HEADER_BYTES: usize = 4;

/// Control type: RTT probe, receiver to phone.
pub const CONTROL_PING: u16 = 1;

/// Control type: RTT reply, phone to receiver.
pub const CONTROL_PONG: u16 = 2;

/// Control type: ask the phone for an IDR frame.
pub const CONTROL_REQUEST_KEYFRAME: u16 = 3;

/// Control type: runtime bitrate change.
pub const CONTROL_SET_BITRATE: u16 = 4;

/// Control type: runtime FPS change.
pub const CONTROL_SET_FPS: u16 = 5;

/// Control type: resolution change.
pub const CONTROL_SET_RESOLUTION: u16 = 6;

/// Control type: codec change.
pub const CONTROL_SET_CODEC: u16 = 7;

/// Control type: start phone-local recording.
pub const CONTROL_START_RECORD: u16 = 8;

/// Control type: stop phone-local recording.
pub const CONTROL_STOP_RECORD: u16 = 9;

/// Control type: mid-stream configuration announcement.
pub const CONTROL_STREAM_CONFIG: u16 = 10;

/// Control type: periodic diagnostics text.
pub const CONTROL_STATS: u16 = 11;

/// Control type: error report.
pub const CONTROL_ERROR: u16 = 12;

/// HELLO_ACK error code: accepted.
pub const ACK_OK: u16 = 0;

/// HELLO_ACK error code: unsupported protocol version.
pub const ACK_BAD_VERSION: u16 = 1;

/// HELLO_ACK error code: token mismatch.
pub const ACK_BAD_TOKEN: u16 = 2;

/// HELLO_ACK error code: unsupported codec.
pub const ACK_UNSUPPORTED_CODEC: u16 = 3;

/// HELLO_ACK error code: unsupported resolution or frame rate.
pub const ACK_UNSUPPORTED_RESOLUTION: u16 = 4;

/// HELLO_ACK error code: a session is already active.
pub const ACK_BUSY: u16 = 5;

/// HELLO_ACK error code: internal receiver error.
pub const ACK_INTERNAL_ERROR: u16 = 6;

/// Ways the protocol can reject input or I/O.
#[derive(Debug, PartialEq, Eq)]
pub enum ProtocolError {
    /// The connection produced fewer bytes than a field needs.
    Truncated,
    /// A field value is outside its declared range.
    BadValue(&'static str),
    /// The magic bytes did not spell `PCAM`.
    BadMagic,
    /// The peer speaks a different protocol version.
    BadVersion(u16),
    /// The kind byte was neither 1 nor 2.
    BadKind(u8),
    /// A frame or control message advertised more bytes than allowed.
    TooLarge {
        /// What was being read when the limit was hit.
        what: &'static str,
        /// The rejected size.
        size_bytes: u64,
    },
    /// A read timed out waiting for the peer.
    Timeout,
    /// The socket returned an I/O error; the error text is logged upstream.
    Io(String),
    /// The peer is not behaving like the v1 protocol at all.
    Malformed,
}

impl From<std::io::Error> for ProtocolError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => ProtocolError::Timeout,
            _ => ProtocolError::Io(error.to_string()),
        }
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, ProtocolError> {
    let window = bytes.get(offset..offset + 2).ok_or(ProtocolError::Truncated)?;
    Ok(u16::from_le_bytes([window[0], window[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ProtocolError> {
    let window = bytes.get(offset..offset + 4).ok_or(ProtocolError::Truncated)?;
    Ok(u32::from_le_bytes([
        window[0],
        window[1],
        window[2],
        window[3],
    ]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, ProtocolError> {
    let window = bytes.get(offset..offset + 8).ok_or(ProtocolError::Truncated)?;
    let mut parts = [0u8; 8];
    parts.copy_from_slice(window);
    Ok(u64::from_le_bytes(parts))
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// The phone's handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    /// Random per-connection identifier.
    pub session_id: u64,
    /// Pre-shared token, zero-padded to 32 bytes.
    pub token: [u8; TOKEN_BYTES],
    /// `CODEC_H264` or `CODEC_HEVC`.
    pub codec: u8,
    /// Stream width in pixels.
    pub width: u16,
    /// Stream height in pixels.
    pub height: u16,
    /// Frames per second.
    pub fps: u8,
    /// 0, 90, 180, or 270 degrees of sender rotation.
    pub rotation: u8,
    /// Handshake flag bits.
    pub flags: u32,
    /// Zero-padded UTF-8 device name.
    pub device_name: [u8; DEVICE_NAME_BYTES],
}

impl Hello {
    /// Serializes into exactly [`HELLO_BYTES`] bytes.
    #[must_use]
    pub fn encode(&self) -> [u8; HELLO_BYTES] {
        let mut bytes = [0u8; HELLO_BYTES];
        write_u32(&mut bytes, 0, MAGIC_U32);
        write_u16(&mut bytes, 4, VERSION);
        write_u16(&mut bytes, 6, MESSAGE_TYPE_HELLO);
        write_u64(&mut bytes, 8, self.session_id);
        bytes[16..16 + TOKEN_BYTES].copy_from_slice(&self.token);
        bytes[48] = self.codec;
        write_u16(&mut bytes, 49, self.width);
        write_u16(&mut bytes, 51, self.height);
        bytes[53] = self.fps;
        bytes[54] = self.rotation;
        write_u32(&mut bytes, 55, self.flags);
        bytes[59..59 + DEVICE_NAME_BYTES].copy_from_slice(&self.device_name);
        bytes
    }

    /// Parses exactly [`HELLO_BYTES`] bytes.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] for a bad magic, a foreign version, or a
    /// field outside its declared range.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != HELLO_BYTES {
            return Err(ProtocolError::Truncated);
        }
        if read_u32(bytes, 0)? != MAGIC_U32 {
            return Err(ProtocolError::BadMagic);
        }
        let version = read_u16(bytes, 4)?;
        if version != VERSION {
            return Err(ProtocolError::BadVersion(version));
        }
        if read_u16(bytes, 6)? != MESSAGE_TYPE_HELLO {
            return Err(ProtocolError::Malformed);
        }
        let codec = bytes[48];
        if codec != CODEC_H264 && codec != CODEC_HEVC {
            return Err(ProtocolError::BadValue("codec"));
        }
        let rotation = bytes[54];
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(ProtocolError::BadValue("rotation"));
        }
        let fps = bytes[53];
        if fps == 0 {
            return Err(ProtocolError::BadValue("fps"));
        }
        let mut token = [0u8; TOKEN_BYTES];
        token.copy_from_slice(&bytes[16..16 + TOKEN_BYTES]);
        let mut device_name = [0u8; DEVICE_NAME_BYTES];
        device_name.copy_from_slice(&bytes[59..59 + DEVICE_NAME_BYTES]);
        Ok(Hello {
            session_id: read_u64(bytes, 8)?,
            token,
            codec,
            width: read_u16(bytes, 49)?,
            height: read_u16(bytes, 51)?,
            fps,
            rotation,
            flags: read_u32(bytes, 55)?,
            device_name,
        })
    }
}

/// The receiver's handshake acknowledgment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HelloAck {
    /// Echoed session identifier.
    pub session_id: u64,
    /// Negotiated width.
    pub width: u16,
    /// Negotiated height.
    pub height: u16,
    /// Negotiated frames per second.
    pub fps: u8,
    /// Negotiated codec.
    pub codec: u8,
    /// Receiver-side bitrate cap in kbps.
    pub max_bitrate_kbps: u32,
    /// Output flags, zero in v1.
    pub output_flags: u32,
    /// Zero on success, otherwise an `ACK_*` code.
    pub error_code: u16,
    /// Zero-padded UTF-8 error or status message.
    pub error_message: [u8; 64],
}

impl HelloAck {
    /// Serializes into exactly [`HELLO_ACK_BYTES`] bytes.
    #[must_use]
    pub fn encode(&self) -> [u8; HELLO_ACK_BYTES] {
        let mut bytes = [0u8; HELLO_ACK_BYTES];
        write_u32(&mut bytes, 0, MAGIC_U32);
        write_u16(&mut bytes, 4, VERSION);
        write_u16(&mut bytes, 6, MESSAGE_TYPE_HELLO_ACK);
        write_u64(&mut bytes, 8, self.session_id);
        write_u16(&mut bytes, 16, self.width);
        write_u16(&mut bytes, 18, self.height);
        bytes[20] = self.fps;
        bytes[21] = self.codec;
        write_u32(&mut bytes, 22, self.max_bitrate_kbps);
        write_u32(&mut bytes, 26, self.output_flags);
        write_u16(&mut bytes, 30, self.error_code);
        bytes[32..96].copy_from_slice(&self.error_message);
        bytes
    }

    /// Parses exactly [`HELLO_ACK_BYTES`] bytes.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] for a bad magic or version.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != HELLO_ACK_BYTES {
            return Err(ProtocolError::Truncated);
        }
        if read_u32(bytes, 0)? != MAGIC_U32 {
            return Err(ProtocolError::BadMagic);
        }
        let version = read_u16(bytes, 4)?;
        if version != VERSION {
            return Err(ProtocolError::BadVersion(version));
        }
        if read_u16(bytes, 6)? != MESSAGE_TYPE_HELLO_ACK {
            return Err(ProtocolError::Malformed);
        }
        let mut error_message = [0u8; 64];
        error_message.copy_from_slice(&bytes[32..96]);
        Ok(HelloAck {
            session_id: read_u64(bytes, 8)?,
            width: read_u16(bytes, 16)?,
            height: read_u16(bytes, 18)?,
            fps: bytes[20],
            codec: bytes[21],
            max_bitrate_kbps: read_u32(bytes, 22)?,
            output_flags: read_u32(bytes, 26)?,
            error_code: read_u16(bytes, 30)?,
            error_message,
        })
    }
}

/// The data-frame header that follows the kind byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// Payload bytes, 1..=`FRAME_BYTES_MAX`.
    pub frame_bytes: u32,
    /// Unix wall-clock microseconds stamped by the sender.
    pub pts_us: u64,
    /// Frame flag bits.
    pub flags: u32,
}

impl FrameHeader {
    /// Serializes into exactly [`FRAME_HEADER_BYTES`] bytes.
    #[must_use]
    pub fn encode(&self) -> [u8; FRAME_HEADER_BYTES] {
        let mut bytes = [0u8; FRAME_HEADER_BYTES];
        write_u32(&mut bytes, 0, self.frame_bytes);
        write_u64(&mut bytes, 4, self.pts_us);
        write_u32(&mut bytes, 12, self.flags);
        // CRC is reserved: v1 trusts the TCP checksum and writes zero.
        write_u32(&mut bytes, 16, 0);
        bytes
    }

    /// Parses exactly [`FRAME_HEADER_BYTES`] bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::TooLarge`] when the frame exceeds
    /// [`FRAME_BYTES_MAX`] and [`ProtocolError::BadValue`] for a zero size.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() != FRAME_HEADER_BYTES {
            return Err(ProtocolError::Truncated);
        }
        let frame_bytes = read_u32(bytes, 0)?;
        if frame_bytes == 0 {
            return Err(ProtocolError::BadValue("frame_bytes"));
        }
        if frame_bytes > FRAME_BYTES_MAX {
            return Err(ProtocolError::TooLarge {
                what: "frame",
                size_bytes: u64::from(frame_bytes),
            });
        }
        Ok(FrameHeader {
            frame_bytes,
            pts_us: read_u64(bytes, 4)?,
            flags: read_u32(bytes, 12)?,
        })
    }
}

/// A control message with its payload in a fixed buffer.
#[derive(Clone, Copy, Debug)]
pub struct ControlMessage {
    /// One of the `CONTROL_*` types.
    pub control_type: u16,
    /// Payload bytes in `payload`.
    pub payload_bytes: u16,
    /// Zero-padded payload.
    pub payload: [u8; CONTROL_PAYLOAD_BYTES_MAX],
}

impl ControlMessage {
    /// Builds an empty control message of `control_type`.
    #[must_use]
    pub fn empty(control_type: u16) -> Self {
        ControlMessage {
            control_type,
            payload_bytes: 0,
            payload: [0; CONTROL_PAYLOAD_BYTES_MAX],
        }
    }

    /// Builds a PING carrying `echo_id`.
    #[must_use]
    pub fn ping(echo_id: u64) -> Self {
        let payload = echo_id.to_le_bytes();
        ControlMessage::with_payload(CONTROL_PING, &payload)
    }

    /// Builds a PONG carrying `echo_id`.
    #[must_use]
    pub fn pong(echo_id: u64) -> Self {
        let payload = echo_id.to_le_bytes();
        ControlMessage::with_payload(CONTROL_PONG, &payload)
    }

    /// Builds a REQUEST_KEYFRAME.
    #[must_use]
    pub fn request_keyframe() -> Self {
        ControlMessage::empty(CONTROL_REQUEST_KEYFRAME)
    }

    /// Builds a SET_BITRATE in kbps.
    #[must_use]
    pub fn set_bitrate(bitrate_kbps: u32) -> Self {
        ControlMessage::with_payload(CONTROL_SET_BITRATE, &bitrate_kbps.to_le_bytes())
    }

    /// Builds a STREAM_CONFIG announcement.
    #[must_use]
    pub fn stream_config(params: &StreamParams) -> Self {
        let mut payload = [0u8; 11];
        payload[0] = params.codec;
        write_u16(&mut payload, 1, params.width);
        write_u16(&mut payload, 3, params.height);
        payload[5] = params.fps;
        payload[6] = params.rotation;
        write_u32(&mut payload, 7, params.flags);
        ControlMessage::with_payload(CONTROL_STREAM_CONFIG, &payload)
    }

    fn with_payload(control_type: u16, payload: &[u8]) -> Self {
        debug_assert!(
            payload.len() <= CONTROL_PAYLOAD_BYTES_MAX,
            "control payload within the protocol limit"
        );
        let take = payload.len().min(CONTROL_PAYLOAD_BYTES_MAX);
        let mut buffer = [0u8; CONTROL_PAYLOAD_BYTES_MAX];
        buffer[..take].copy_from_slice(&payload[..take]);
        ControlMessage {
            control_type,
            payload_bytes: take as u16,
            payload: buffer,
        }
    }

    /// Parses a control message body of `payload_bytes` from `bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::TooLarge`] when the payload would exceed
    /// [`CONTROL_PAYLOAD_BYTES_MAX`] bytes.
    pub fn decode(
        control_type: u16,
        payload_bytes: usize,
        bytes: &[u8],
    ) -> Result<Self, ProtocolError> {
        if payload_bytes > CONTROL_PAYLOAD_BYTES_MAX {
            return Err(ProtocolError::TooLarge {
                what: "control payload",
                size_bytes: payload_bytes as u64,
            });
        }
        if bytes.len() != payload_bytes {
            return Err(ProtocolError::Truncated);
        }
        let mut message = ControlMessage {
            control_type,
            payload_bytes: payload_bytes as u16,
            payload: [0; CONTROL_PAYLOAD_BYTES_MAX],
        };
        message.payload[..payload_bytes].copy_from_slice(&bytes[..payload_bytes]);
        Ok(message)
    }

    /// Serializes the full on-wire message including the kind byte.
    #[must_use]
    pub fn encode_wire(&self) -> [u8; CONTROL_PAYLOAD_BYTES_MAX + CONTROL_HEADER_BYTES + 1] {
        let mut bytes = [0u8; CONTROL_PAYLOAD_BYTES_MAX + CONTROL_HEADER_BYTES + 1];
        bytes[0] = STREAM_KIND_CONTROL;
        write_u16(&mut bytes, 1, self.control_type);
        write_u16(&mut bytes, 3, self.payload_bytes);
        let payload_bytes = usize::from(self.payload_bytes);
        bytes[5..5 + payload_bytes].copy_from_slice(&self.payload[..payload_bytes]);
        bytes
    }
}

/// Stream parameters announced by HELLO or STREAM_CONFIG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamParams {
    /// `CODEC_H264` or `CODEC_HEVC`.
    pub codec: u8,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// Frames per second.
    pub fps: u8,
    /// 0, 90, 180, or 270 degrees.
    pub rotation: u8,
    /// Handshake flag bits.
    pub flags: u32,
}

impl StreamParams {
    /// Extracts the stream parameters carried by a [`Hello`].
    #[must_use]
    pub fn from_hello(hello: &Hello) -> Self {
        StreamParams {
            codec: hello.codec,
            width: hello.width,
            height: hello.height,
            fps: hello.fps,
            rotation: hello.rotation,
            flags: hello.flags,
        }
    }

    /// Parses a STREAM_CONFIG control payload.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] when the payload is not exactly 11 bytes
    /// or a field is outside its range.
    pub fn from_stream_config(message: &ControlMessage) -> Result<Self, ProtocolError> {
        if message.control_type != CONTROL_STREAM_CONFIG
            || usize::from(message.payload_bytes) != 11
        {
            return Err(ProtocolError::Malformed);
        }
        let codec = message.payload[0];
        if codec != CODEC_H264 && codec != CODEC_HEVC {
            return Err(ProtocolError::BadValue("codec"));
        }
        let rotation = message.payload[6];
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(ProtocolError::BadValue("rotation"));
        }
        let fps = message.payload[5];
        if fps == 0 {
            return Err(ProtocolError::BadValue("fps"));
        }
        Ok(StreamParams {
            codec,
            width: read_u16(&message.payload, 1)?,
            height: read_u16(&message.payload, 3)?,
            fps,
            rotation,
            flags: read_u32(&message.payload, 7)?,
        })
    }
}

/// Reads exactly `out.len()` bytes, honoring the stream's read timeout.
///
/// # Errors
///
/// Returns [`ProtocolError::Timeout`] on a read timeout, `Truncated` on EOF,
/// and `Io` for other socket errors.
pub fn read_exact_or_timeout(
    stream: &mut TcpStream,
    out: &mut [u8],
) -> Result<(), ProtocolError> {
    let mut filled_bytes = 0;
    while filled_bytes < out.len() {
        match stream.read(&mut out[filled_bytes..]) {
            Ok(0) => return Err(ProtocolError::Truncated),
            Ok(read_bytes) => filled_bytes += read_bytes,
            Err(error)
                if error.kind() == ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(error) => return Err(ProtocolError::from(error)),
        }
    }
    Ok(())
}

/// Writes all bytes, retrying `EINTR`.
///
/// # Errors
///
/// Returns [`ProtocolError::Io`] on socket errors.
pub fn write_all_retrying(
    stream: &mut TcpStream,
    bytes: &[u8],
) -> Result<(), ProtocolError> {
    let mut written_bytes = 0;
    while written_bytes < bytes.len() {
        match stream.write(&bytes[written_bytes..]) {
            Ok(0) => return Err(ProtocolError::Io("socket write made no progress".into())),
            Ok(sent_bytes) => written_bytes += sent_bytes,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(ProtocolError::from(error)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hello() -> Hello {
        let mut token = [0u8; TOKEN_BYTES];
        token[..7].copy_from_slice(b"secret!");
        let mut device_name = [0u8; DEVICE_NAME_BYTES];
        device_name[..9].copy_from_slice(b"SM-S908B");
        Hello {
            session_id: 0x0102_0304_0506_0708,
            token,
            codec: CODEC_HEVC,
            width: 3840,
            height: 2160,
            fps: 30,
            rotation: 90,
            flags: HELLO_FLAG_RECORDING,
            device_name,
        }
    }

    #[test]
    fn hello_round_trips() {
        let hello = sample_hello();
        let bytes = hello.encode();
        assert_eq!(bytes.len(), HELLO_BYTES);
        assert_eq!(&bytes[..4], b"PCAM");
        assert_eq!(Hello::decode(&bytes), Ok(hello));
    }

    #[test]
    fn hello_rejects_bad_magic_and_version() {
        let mut bytes = sample_hello().encode();
        bytes[0] = b'X';
        assert_eq!(Hello::decode(&bytes), Err(ProtocolError::BadMagic));
        let mut bytes = sample_hello().encode();
        bytes[5] = 9;
        assert_eq!(
            Hello::decode(&bytes),
            Err(ProtocolError::BadVersion(0x0901))
        );
    }

    #[test]
    fn hello_rejects_bad_rotation_codec_and_truncation() {
        let mut bytes = sample_hello().encode();
        bytes[54] = 45;
        assert_eq!(
            Hello::decode(&bytes),
            Err(ProtocolError::BadValue("rotation"))
        );
        let mut bytes = sample_hello().encode();
        bytes[48] = 7;
        assert_eq!(Hello::decode(&bytes), Err(ProtocolError::BadValue("codec")));
        assert_eq!(
            Hello::decode(&bytes[..40]),
            Err(ProtocolError::Truncated)
        );
    }

    #[test]
    fn hello_ack_round_trips() {
        let mut error_message = [0u8; 64];
        error_message[..4].copy_from_slice(b"busy");
        let ack = HelloAck {
            session_id: 7,
            width: 1920,
            height: 1080,
            fps: 30,
            codec: CODEC_H264,
            max_bitrate_kbps: 6000,
            output_flags: 0,
            error_code: ACK_OK,
            error_message,
        };
        let bytes = ack.encode();
        assert_eq!(bytes.len(), HELLO_ACK_BYTES);
        assert_eq!(HelloAck::decode(&bytes), Ok(ack));
    }

    #[test]
    fn frame_header_round_trips_and_limits() {
        let header = FrameHeader {
            frame_bytes: 123_456,
            pts_us: 1_700_000_000_000_000,
            flags: 1,
        };
        let bytes = header.encode();
        assert_eq!(bytes.len(), FRAME_HEADER_BYTES);
        assert_eq!(FrameHeader::decode(&bytes), Ok(header));

        let oversized = FrameHeader {
            frame_bytes: FRAME_BYTES_MAX + 1,
            pts_us: 0,
            flags: 0,
        };
        assert_eq!(
            FrameHeader::decode(&oversized.encode()),
            Err(ProtocolError::TooLarge {
                what: "frame",
                size_bytes: u64::from(FRAME_BYTES_MAX + 1),
            })
        );
    }

    #[test]
    fn control_ping_round_trips() {
        let ping = ControlMessage::ping(0xABCD_1234);
        let bytes = ping.encode_wire();
        assert_eq!(bytes[0], STREAM_KIND_CONTROL);
        let control_type = read_u16(&bytes, 1).expect("type offset is in bounds");
        let payload_bytes = usize::from(read_u16(&bytes, 3).expect("length offset is in bounds"));
        let decoded =
            ControlMessage::decode(control_type, payload_bytes, &bytes[5..5 + payload_bytes])
                .expect("round trip parses");
        assert_eq!(decoded.control_type, CONTROL_PING);
        assert_eq!(read_u64(&decoded.payload, 0), Ok(0xABCD_1234));
    }

    #[test]
    fn stream_config_round_trips() {
        let params = StreamParams {
            codec: CODEC_H264,
            width: 1920,
            height: 1080,
            fps: 60,
            rotation: 180,
            flags: 0,
        };
        let message = ControlMessage::stream_config(&params);
        assert_eq!(message.payload_bytes, 11);
        assert_eq!(StreamParams::from_stream_config(&message), Ok(params));
    }

    #[test]
    fn stream_config_rejects_short_payload() {
        let message = ControlMessage::empty(CONTROL_STREAM_CONFIG);
        assert_eq!(
            StreamParams::from_stream_config(&message),
            Err(ProtocolError::Malformed)
        );
    }
}
