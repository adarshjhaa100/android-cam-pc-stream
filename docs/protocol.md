# Wire protocol v1

This document is the normative specification for the `android-cam-pc-stream`
wire protocol. The design document (section 7) sketches the protocol; this
file fixes the details that both implementations must agree on. Where the
design document and this file differ, this file wins for v1 implementations.

## 1. General rules

- All integers are **little-endian**.
- Messages are serialized field by field. Implementations must not cast raw
  network bytes to C/Rust structs.
- Every message and every field has a fixed maximum size.
- The magic bytes on the wire are the four ASCII bytes `P`, `C`, `A`, `M`.
  Read as a little-endian `u32`, the value is `0x4D414350`.
- Version is `1`. A version mismatch fails the handshake with a clear error.
- v1 uses one TCP connection for both directions. The phone is the client,
  the Linux receiver is the listener.

## 2. Limits

| Constant | Value | Notes |
|---|---:|---|
| `HANDSHAKE_BYTES_MAX` | 256 | HELLO and HELLO_ACK are far below this |
| `CONTROL_BYTES_MAX` | 4096 | Includes kind byte, type, length, payload |
| `CONTROL_PAYLOAD_BYTES_MAX` | 4092 | Payload only |
| `FRAME_BYTES_MAX` | 16777216 (16 MiB) | Generous for 4K keyframes |
| `FRAME_QUEUE_DEPTH_MAX` | 4 | Bounded frame queue on both sides |
| `LOG_LINES_MAX` | 4096 | Diagnostics log ring |
| `DEVICE_NAME_BYTES_MAX` | 32 | UTF-8, zero-padded |
| `TOKEN_BYTES` | 32 | Pre-shared token, zero-padded |
| `STATS_TEXT_BYTES_MAX` | 512 | STATS payload, zero-padded ASCII |
| `ERROR_MESSAGE_BYTES_MAX` | 60 | ERROR payload message, zero-padded |

If a frame exceeds `FRAME_BYTES_MAX`, the sender drops it and requests a
keyframe; the receiver treats it as a protocol error and closes the
connection.

## 3. Connection flow

```text
phone                                receiver
  │ connect TCP ────────────────────────────►
  │ HELLO ─────────────────────────────────►
  │ ◄──────────────────────────── HELLO_ACK
  │ frames + control ◄──────────► control + frames never
  │ (kind 1 / 2)                 (kind 2 only)
```

After the handshake, **every message in both directions is prefixed with a
one-byte kind**:

| Kind | Meaning |
|---:|---|
| 1 | Data frame (phone → receiver only) |
| 2 | Control message (both directions) |

The kind byte resolves the frame/control multiplexing that the design
document left open, at a cost of one byte per message.

Timeouts:

- The receiver closes a connection if the HELLO does not arrive within 5 s.
- The receiver sends `PING` once per second while streaming.
- The receiver closes a connection if no bytes arrive for 10 s.
- The phone reconnects with a **new** `session_id` after a disconnect.

## 4. Handshake

### 4.1 HELLO (phone → receiver, 91 bytes)

| Field | Type | Value |
|---|---|---|
| magic | u32 | `0x4D414350` (bytes `PCAM`) |
| version | u16 | 1 |
| type | u16 | 1 (`HELLO`) |
| session_id | u64 | Random per connection |
| token | u8[32] | Pre-shared token, zero-padded |
| codec | u8 | 1 = H.264, 2 = HEVC |
| width | u16 | Stream width |
| height | u16 | Stream height |
| fps | u8 | Frames per second |
| rotation | u8 | 0, 90, 180, 270 |
| flags | u32 | Bit field, see below |
| device_name | u8[32] | UTF-8, zero-padded |

Handshake flags:

| Bit | Meaning |
|---:|---|
| 0 | Sender is recording locally |
| 1 | Sender diagnostics overlay is on |

### 4.2 HELLO_ACK (receiver → phone, 96 bytes)

| Field | Type | Value |
|---|---|---|
| magic | u32 | `0x4D414350` |
| version | u16 | 1 |
| type | u16 | 2 (`HELLO_ACK`) |
| session_id | u64 | Echoed from HELLO |
| width | u16 | Possibly reduced by the receiver |
| height | u16 | Possibly reduced by the receiver |
| fps | u8 | Possibly reduced by the receiver |
| codec | u8 | Possibly changed by the receiver |
| max_bitrate_kbps | u32 | Receiver-side bitrate cap |
| output_flags | u32 | Bit field, see below |
| error_code | u16 | 0 = accepted, see below |
| error_message | u8[64] | UTF-8, zero-padded |

Output flags: all zero in v1.

Error codes:

| Code | Meaning |
|---:|---|
| 0 | Accepted |
| 1 | Unsupported protocol version |
| 2 | Token mismatch |
| 3 | Unsupported codec |
| 4 | Unsupported resolution or frame rate |
| 5 | Receiver busy (a session is already active) |
| 6 | Internal receiver error |

A bad magic or a malformed HELLO is closed without a HELLO_ACK; no response
is sent because the peer identity and protocol are unknown.

## 5. Data frame (phone → receiver)

| Field | Type | Value |
|---|---|---|
| kind | u8 | 1 |
| frame_bytes | u32 | 1..=`FRAME_BYTES_MAX`; 0 is invalid |
| pts_us | u64 | Sender presentation timestamp in microseconds |
| flags | u32 | Bit field, see below |
| crc32c | u32 | 0 in v1 (TCP checksum is trusted); nonzero is ignored |
| payload | u8[frame_bytes] | Annex B H.264/HEVC |

Frame flags:

| Bit | Meaning |
|---:|---|
| 0 | Keyframe (IDR) |
| 1 | Codec config (SPS/PPS or VPS/SPS/PPS) |

Codec-config buffers are always sent before the keyframe that needs them.
The receiver treats them as pipeline configuration, not as display frames.

## 6. Control messages (both directions)

| Field | Type | Value |
|---|---|---|
| kind | u8 | 2 |
| type | u16 | See table |
| length | u16 | 0..=`CONTROL_PAYLOAD_BYTES_MAX` |
| payload | u8[length] | Type-specific, see below |

| Type | Name | Direction | Payload |
|---:|---|---|---|
| 1 | `PING` | receiver → phone | u64 `echo_id` |
| 2 | `PONG` | phone → receiver | u64 `echo_id` |
| 3 | `REQUEST_KEYFRAME` | receiver → phone | empty |
| 4 | `SET_BITRATE` | receiver → phone | u32 `bitrate_kbps` |
| 5 | `SET_FPS` | receiver → phone | u8 `fps` |
| 6 | `SET_RESOLUTION` | receiver → phone | u16 `width`, u16 `height` |
| 7 | `SET_CODEC` | receiver → phone | u8 `codec` |
| 8 | `START_RECORD` | receiver → phone | empty |
| 9 | `STOP_RECORD` | receiver → phone | empty |
| 10 | `STREAM_CONFIG` | phone → receiver | u8 `codec`, u16 `width`, u16 `height`, u8 `fps`, u8 `rotation`, u32 `flags` |
| 11 | `STATS` | both | Zero-padded ASCII, `key=value` pairs separated by `;` |
| 12 | `ERROR` | both | u8 `severity`, u16 `code`, u8[60] `message` |

Unknown control types are ignored with a warning; forward compatibility is
preserved because every message carries its length.

`ERROR` severity: 1 = warn (stream continues), 2 = fatal (sender or receiver
will stop). `STATS` keys are not fixed by this version; implementations must
parse tolerantly and must not allocate based on the content.

## 7. Reconnect and keyframes

- The phone reconnects with a new `session_id` and resends the handshake.
- After a reconnect the phone sends SPS/PPS (codec-config frames) and an
  immediate keyframe before any other frame.
- The receiver sends `REQUEST_KEYFRAME` after any frame loss, decoder reset,
  or its own pipeline restart.
- If caps change mid-connection (`STREAM_CONFIG`), the receiver restarts its
  pipeline in a controlled reconfiguring state and then requests a keyframe.

## 8. UDP/RTP-lite (v2, not implemented)

Reserved. See the design document, section 7.7.
