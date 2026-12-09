# Android Camera → PC Stream

## Design and Implementation Plan

**Status:** design draft only. No implementation has started.

**Working name:** `android-cam-pc-stream`

**Target devices:** Samsung Galaxy S22 Ultra, Samsung Galaxy S24+, x86-64 Linux with Intel and NVIDIA GPUs, Apple M1 running Asahi Linux.

**Primary goal:** use a phone as a low-latency 4K wireless camera for a Linux machine, expose it as a normal V4L2 webcam, and optionally record 4K locally on the phone and/or on the Linux receiver.

**Secondary goal:** a diagnostics experience comparable to `htop`: live resource usage, stream health, encoder/decoder statistics, and logs on both sides.

---

## 1. TL;DR

Build two applications:

1. **Android sender** — C17 + `rawdrawandroid`, NDK Camera2, MediaCodec, MediaMuxer, TCP, native diagnostics overlay.
2. **Linux receiver** — Rust + GStreamer, `v4l2loopback`, compressed recording, `htop`-style TUI diagnostics.

The wire format starts as a small framed TCP protocol. If 4K TCP proves too sensitive to Wi-Fi jitter, add a custom UDP/RTP-lite data plane with a TCP control channel.

Defaults:

- 4K30 H.264 for maximum compatibility.
- HEVC toggle for lower bitrate and better 4K efficiency.
- 4K60 experimental, enabled only after device/thermal/network validation.
- 4K virtual camera plus a scaled 1080p virtual camera for conferencing apps.
- Phone-local MP4 recording and optional Linux-side compressed recording.
- Video only in v1. Audio is explicitly out of scope.

Language choice:

- **Android: C17.** `rawdrawandroid` is C, the NDK APIs are C, and this gives the smallest, most direct binary. Rust on Android is possible via `cargo-ndk`, but it adds build-system risk without helping the camera/encoder path.
- **Linux: Rust.** The receiver does untrusted network parsing, state management, and terminal UI; Rust gives memory safety with a strict TigerStyle subset. C is a viable fallback if a single-language codebase becomes more important.

TigerStyle is treated as a hard engineering constraint, not a slogan. See section 10.

---

## 2. Goals and non-goals

### 2.1 Goals

- 4K30 end-to-end on both phones, with 4K60 as an experimental mode.
- 4K local recording on the phone.
- 4K virtual webcam on Linux, plus 1080p fallback/scaled output.
- Wireless operation over Wi-Fi; no USB requirement for normal use.
- Works on x86-64 Intel/NVIDIA and on Asahi/M1.
- HEVC support with H.264 fallback.
- Runtime toggles for camera, resolution, frame rate, codec, bitrate, recording, and streaming.
- Diagnostics: per-core CPU, memory, battery/thermal, Wi-Fi, encoder/decoder queues, FPS, bitrate, latency estimate, dropped frames, logs.
- Reconnect after Wi-Fi interruption without restarting the apps.
- Predictable, bounded resource usage.

### 2.2 Non-goals for v1

- Audio capture or a virtual microphone.
- Cloud relay, NAT traversal, or internet exposure.
- Windows or macOS receiver.
- iOS sender.
- Multiple simultaneous phones.
- Guaranteed 4K60 on every phone.
- Hardware video decode on Asahi unless the kernel/driver exposes it.
- A general-purpose streaming platform or plugin system.

### 2.3 Stretch goals

- mDNS/QR-code discovery.
- HMAC challenge-response or TLS.
- UDP/RTP-lite transport with keyframe requests.
- 4K60 on devices that pass thermal and encoder validation.
- Optional preview on the phone.
- Systemd user service and desktop autostart.

---

## 3. Device and platform assumptions

| Platform | Assumption | Must verify |
|---|---|---|
| Galaxy S22 Ultra | Android 16 per user; Camera2 exposes 4K30; MediaCodec has H.264 and/or HEVC 4K encoder | Actual OS build, 4K30/4K60 stream configurations, encoder profiles/levels, thermal behavior |
| Galaxy S24+ | Android 16; Camera2 exposes 4K30/4K60; MediaCodec has H.264 and HEVC 4K encoder | Same as above |
| x86-64 laptop | Intel iGPU + NVIDIA dGPU; GStreamer available; `v4l2loopback` available | VA-API driver, NVDEC/GStreamer `nvcodec`, PRIME behavior, decoder selection |
| Apple M1 / Asahi | 16K-page kernel; software video decode is the safe assumption; `v4l2loopback` may need validation | `v4l2loopback` build/load, 4K H.264/HEVC decode CPU cost, PipeWire/Flatpak behavior |
| Linux distro | Debian/Ubuntu, Fedora, Arch, Asahi Fedora are all targets | Package names, GStreamer plugin availability, kernel headers |

Important: Samsung may expose 4K to third-party Camera2 apps, but 4K60 and specific codecs are not guaranteed. The app must query capabilities at runtime and fall back deterministically.

---

## 4. Architecture

### 4.1 High-level data flow

```text
┌──────────────────────────── Android phone ────────────────────────────┐
│                                                                       │
│  Camera2 NDK                                                          │
│      │  zero-copy surface                                             │
│      ▼                                                                │
│  MediaCodec H.264/HEVC hardware encoder                               │
│      │                                                                │
│      ├──────────────► MediaMuxer ──► local MP4 recording              │
│      │                                                                │
│      └──────────────► frame pool ──► TCP data plane (v1)              │
│                              │         or UDP/RTP-lite (v2)           │
│                              │                                        │
│  diagnostics sampler ◄───────┴────── control channel ◄────────────┐   │
│                                                                   │   │
└───────────────────────────────────────────────────────────────────┼───┘
                                                                    │
                              Wi-Fi 5/6 GHz                         │
                                                                    │
┌──────────────────────────── Linux receiver ───────────────────────┼───┐
│                                                                   │   │
│  TCP control/data reader ──► protocol parser ──► frame queue      │   │
│                                                       │           │   │
│                                                       ▼           │   │
│  GStreamer: appsrc → h264parse/h265parse → tee ──► recording      │   │
│                                               │                   │   │
│                                               ▼                   │   │
│                                         decodebin                 │   │
│                                               │                   │   │
│                                               ▼                   │   │
│                                      videoconvert → NV12          │   │
│                                               │                   │   │
│                          ┌────────────────────┴──────────────┐    │   │
│                          ▼                                   ▼    │   │
│                 /dev/video10 (4K)                  /dev/video11   │   │
│                 OBS / recording                    (1080p scaled) │   │
│                                                                   │   │
│  diagnostics sampler ──► metrics ring ──► TUI (htop-like)         │   │
│                                                                   │   │
└───────────────────────────────────────────────────────────────────────┘
```

### 4.2 Control plane vs data plane

- **Data plane:** encoded H.264/HEVC frames from the phone to the receiver. No allocations, no logging, no dynamic dispatch, no blocking I/O inside the frame path.
- **Control plane:** handshake, configuration changes, keyframe requests, recording commands, ping/RTT, diagnostics. May allocate at startup, may log, may be slower.

TigerStyle requires the data plane to be boring and predictable. The control plane can be more expressive but still bounded.

### 4.3 Threading model

**Android:**

| Thread | Responsibility |
|---|---|
| Main/UI thread | rawdraw rendering, touch input, settings, diagnostics overlay |
| Camera looper thread | Camera2 NDK callbacks, device/session state |
| Encoder output thread | MediaCodec output buffers, frame pool fan-out, muxer/network handoff |
| Network thread | TCP connect/send, control receive, reconnect, RTT |
| Muxer thread | MP4 recording writes, storage checks |
| Diagnostics thread | 1 Hz `/proc`, `/sys`, battery, Wi-Fi, queue snapshots |
| Log thread | Fixed ring buffer drain to logcat/file (optional; may be synchronous) |

Camera → encoder is a zero-copy surface path. Encoder output is copied once into a fixed frame pool so the network and muxer can each retain/release frames.

**Linux:**

| Thread | Responsibility |
|---|---|
| Network reader | TCP accept/read, protocol parse, frame queue |
| Control writer | PING/PONG, keyframe requests, config commands |
| GStreamer pipeline | Parsing, tee, decode, conversion, v4l2sink, recording |
| Diagnostics sampler | 1 Hz `/proc`, `/sys`, GPU, decoder counters |
| TUI thread | Terminal rendering and keyboard input |
| Logger | Ring buffer + optional file |

No async runtime is required. A blocking network thread with bounded queues is simpler and easier to reason about than a large async task graph. If UDP is added, the reader can use `poll()`/`epoll()` with fixed timeouts.

### 4.4 State machines

**Android sender:**

```text
BOOT
  → PERMISSION
  → IDLE
  → CAMERA_OPEN
  → ENCODER_CONFIG
  → STREAMING
  → RECONFIGURING → STREAMING
  → ERROR → IDLE / SHUTDOWN
```

Network substate:

```text
DISCONNECTED → CONNECTING → HANDSHAKE → CONNECTED → STREAMING → RECONNECTING
```

**Linux receiver:**

```text
START
  → LISTEN
  → HANDSHAKE
  → STREAMING
  → RECORDING (substate)
  → RECONFIGURING
  → ERROR / LISTEN
```

Every transition is explicit. Every state has defined entry/exit actions. Invalid transitions assert and shut down; they do not silently continue.

### 4.5 Component boundaries

Android modules:

- `app` — lifecycle, state machine, orchestration.
- `camera` — Camera2 NDK wrapper.
- `encoder` — MediaCodec wrapper, codec configuration, keyframe requests.
- `muxer` — MediaMuxer wrapper, recording lifecycle.
- `net` — TCP transport, framing, control messages, reconnect.
- `protocol` — serialization/deserialization, fixed limits.
- `frame_pool` — fixed-size encoded-frame pool with refcounts.
- `diag` — metrics collection and snapshots.
- `ui` — rawdraw screens, settings, diagnostics overlay.
- `config` — validated settings, persistence.
- `log` — fixed ring buffer and logcat/file output.
- `ring_buffer` — bounded byte/line ring.

Linux modules:

- `main` — startup, signal handling, wiring.
- `cli` — explicit argument parsing.
- `config` — validated configuration.
- `net` — listener, reader, control channel, reconnect.
- `protocol` — fixed-layout message parsing, limits.
- `pipeline` — GStreamer pipeline, appsrc, tee, recording.
- `v4l2` — device discovery/format helpers, `v4l2loopback` checks.
- `record` — recording lifecycle and file naming.
- `diag` — metrics sampling, snapshots.
- `tui` — htop-like terminal UI.
- `log` — bounded ring buffer, file output.
- `state` — explicit receiver state machine.

---

## 5. Android sender design

### 5.1 App shell and UI

Use `rawdrawandroid` for:

- NativeActivity lifecycle.
- EGL window.
- Touch/keyboard input.
- JNI permission helpers.
- Minimal APK packaging.

The UI is intentionally simple and text-heavy:

- **Home:** stream status, resolution, codec, FPS, bitrate, latency, recording status.
- **Settings:** camera (back/front), resolution, FPS, codec, bitrate, target host/port, recording on/off, diagnostics overlay, log level.
- **Diagnostics:** htop-like grid with CPU, memory, battery/thermal, Wi-Fi, encoder queue, network queue, dropped frames, logs.
- **Recording:** start/stop, file name, free space, elapsed time.

Do not render a camera preview by default. A preview adds a second camera output and can reduce 4K support/performance. If preview is needed later, add it at low resolution and make it optional.

Touch behavior:

- Tap top-right: toggle diagnostics overlay.
- Long-press top-right: settings.
- Volume up/down: switch diagnostics page.
- Back: leave settings / stop stream with confirmation.

### 5.2 Permissions and lifecycle

Required permissions:

- `android.permission.CAMERA`
- `android.permission.INTERNET`
- `android.permission.ACCESS_NETWORK_STATE`
- `android.permission.WAKE_LOCK`
- `android.permission.FOREGROUND_SERVICE` (v2)
- `android.permission.FOREGROUND_SERVICE_CAMERA` (v2)
- `android.permission.POST_NOTIFICATIONS` (v2, Android 13+)
- Optional: Wi-Fi RSSI permission if used (`NEARBY_WIFI_DEVICES` on Android 13+ or location permission, depending on API)

`rawdrawandroid` exposes `AndroidRequestAppPermissions()` and `AndroidHasPermissions()`. The request helper is fire-and-forget: it calls `requestPermissions()` and does not wait. The app must poll `AndroidHasPermissions("android.permission.CAMERA")` after resume and only then open the camera.

v1 lifecycle:

- Keep the activity foreground.
- Set `AWINDOW_FLAG_KEEP_SCREEN_ON`.
- Stop camera/encoder on pause; restart on resume.
- This is the simplest reliable path.

v2 lifecycle:

- Add a foreground service with `android:foregroundServiceType="camera"`.
- Start it from the visible activity.
- Notification with a Stop action.
- Service owns camera/encoder/network; activity becomes UI/diagnostics.
- This allows screen-off operation.
- Android 14+ while-in-use restrictions mean the service must be started while the app is visible; do not attempt background auto-start.

### 5.3 Camera2 NDK

Pipeline:

1. `ACameraManager_create()`.
2. Enumerate camera IDs; choose back camera by default.
3. Read `ACameraMetadata`:
   - `ACAMERA_LENS_FACING`
   - `ACAMERA_SENSOR_ORIENTATION`
   - `ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS`
   - `ACAMERA_CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES`
4. Select a 3840×2160 output configuration that supports surface output and 30/60 fps.
5. Open the camera with `ACameraManager_openCamera()`.
6. Create a capture session with the MediaCodec input surface as the only output.
7. Build a repeating request from `TEMPLATE_RECORD`.
8. Set:
   - `CONTROL_AE_TARGET_FPS_RANGE` to the requested FPS.
   - `CONTROL_AF_MODE_CONTINUOUS_VIDEO` when available.
   - `CONTROL_AE_MODE_ON`.
   - `CONTROL_AWB_MODE_AUTO`.
   - Optional: `CONTROL_VIDEO_STABILIZATION_MODE_ON` (may crop and cost power).
9. `ACameraCaptureSession_setRepeatingRequest()`.

Fallbacks:

- If 4K30 is not available, try 4K at the nearest supported FPS.
- If 4K is unavailable, fall back to 1080p30/60 and surface a clear UI warning.
- If the selected codec cannot configure at 4K, retry with the other codec.
- If the camera disconnects, close, release, and reopen with backoff.

Orientation:

- Camera output is sensor-oriented.
- Do not rotate frames on the phone by default; send a `rotation` field in the handshake.
- The Linux receiver applies rotation with `videoflip`/GPU transform.
- For the best 4K performance, recommend holding the phone in the orientation that yields `rotation = 0`.

### 5.4 MediaCodec encoder

Configure `video/avc` first, `video/hevc` when selected or when H.264 4K fails.

Suggested format keys:

| Key | Value |
|---|---|
| MIME | `video/avc` or `video/hevc` |
| width | 3840 |
| height | 2160 |
| frame-rate | 30 (or 60 experimental) |
| bitrate | 25 Mbps H.264 4K30; 15 Mbps HEVC 4K30; 50 Mbps H.264 4K60; 30 Mbps HEVC 4K60 |
| bitrate-mode | CBR (2) |
| i-frame-interval | 1 second |
| color-format | surface |
| profile/level | let the encoder choose; validate 4K level support |
| max B-frames | 0 if exposed |

Flow:

1. Create encoder by type.
2. Configure with `AMEDIAFORMAT_COLOR_FormatSurface`.
3. `AMediaCodec_createInputSurface()`.
4. Start the encoder.
5. Pass the surface to Camera2.
6. Read output buffers on the encoder thread.

Output handling:

- `AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED`: read `csd-0`/`csd-1` or the codec-config buffer; store SPS/PPS.
- `AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG`: do not send as a normal frame; prepend to the next keyframe or send as a configuration frame.
- `AMEDIACODEC_BUFFER_FLAG_KEY_FRAME`: mark the frame.
- Copy the encoded bytes once into a fixed frame-pool slot.
- Release the MediaCodec buffer immediately.
- Fan out the frame to the network queue and the muxer queue via refcounts.

Runtime controls:

- Bitrate: `AMediaCodec_setParameters()` with `video-bitrate`.
- Keyframe: `AMediaCodec_setParameters()` with `request-sync`.
- FPS: restart the capture session/encoder unless the device supports runtime FPS changes.
- Resolution/codec: full reconfiguration.

If 4K H.264 configuration fails:

1. Try HEVC 4K.
2. Try H.264 1080p60.
3. Try HEVC 1080p60.
4. Report a fatal error with the exact MediaCodec error and supported capabilities.

### 5.5 Local recording

Use `AMediaMuxer`:

- Output format: MPEG-4.
- Add a video track with the encoder output format.
- Start after the first keyframe/codec config.
- Write sample data with the encoder `BufferInfo` timestamps and flags.
- Stop and delete cleanly.

Recording policy:

- Recording is independent of streaming.
- A bounded muxer queue holds encoded frames.
- If the muxer queue is full or storage is low, stop recording with a clear error; never silently drop frames into a corrupt file.
- Prefer app-specific external storage, e.g. `/sdcard/Android/data/<package>/files/recordings/`, so no storage permission is needed and files are easy to `adb pull`.
- File name: `androidcam_YYYYMMDD_HHMMSS_4k30_hevc.mp4`.
- Check free space before starting; estimate bitrate × duration.
- 4K30 H.264 at 25 Mbps ≈ 11.25 GB/hour.
- 4K30 HEVC at 15 Mbps ≈ 6.75 GB/hour.
- 4K60 at 50–100 Mbps ≈ 22.5–45 GB/hour.

### 5.6 Networking

v1: phone is the TCP client, Linux is the listener.

Reasons:

- Avoids inbound firewall rules on the phone.
- The Linux host is easy to reach on the LAN.
- Reconnect logic is simpler on the phone.

Flow:

1. Read target host/port from settings.
2. Connect with a bounded timeout.
3. Send handshake.
4. Wait for `HELLO_ACK`.
5. Start sending frames.
6. Read control messages on a separate thread or `poll()` loop.
7. On disconnect, enter `RECONNECTING` with bounded exponential backoff (1 s → 30 s).
8. On reconnect, resend handshake and SPS/PPS, then request a keyframe.

Socket options:

- `TCP_NODELAY`.
- `SO_SNDBUF` and `SO_RCVBUF` several MB for 4K.
- Non-blocking sends or a send thread with a bounded queue.
- If the send queue backs up, drop non-key frames and request a keyframe; do not queue seconds of video.

For debugging, support USB via `adb reverse tcp:5000 tcp:5000` and connect to `127.0.0.1:5000`. This is not the production path, but it isolates Wi-Fi problems.

### 5.7 Settings and persistence

Use a small, versioned, validated configuration file in app-internal storage. Do not add a JSON library.

Suggested text format:

```text
version=1
camera=back
width=3840
height=2160
fps=30
codec=auto
bitrate_kbps=25000
target_host=192.168.1.10
target_port=5000
record=false
diagnostics=true
log_level=info
```

Validation rules:

- Width/height/FPS/codec must be supported by the selected camera and encoder.
- Bitrate within a fixed min/max.
- Host/port non-empty and within range.
- Unknown keys are rejected, not ignored.
- Missing keys use explicit defaults.

Persist only after validation. On startup, if the file is corrupt, log the error and use defaults.

### 5.8 Diagnostics on Android

Sampler runs at 1 Hz on a dedicated thread. It publishes an immutable snapshot to the UI.

Metrics:

| Metric | Source |
|---|---|
| Capture FPS | Camera2 frame count / time |
| Encode FPS | MediaCodec output count / time |
| Bitrate | Sliding 1 s byte counter |
| Frame size | Last/avg encoded bytes |
| Encoder queue | Frame pool / output queue depth |
| Network queue | Send queue depth |
| Dropped frames | Explicit counter |
| Reconnects | Explicit counter |
| RTT | Control PING/PONG |
| CPU per core | `/proc/stat` |
| Memory | `/proc/meminfo` |
| Battery level/temp | `/sys/class/power_supply/battery/` or JNI BatteryManager |
| Thermal | `/sys/class/thermal/thermal_zone*/` |
| Wi-Fi RSSI/link | JNI WifiManager/ConnectivityManager, if permitted |
| Recording rate | Muxer bytes / time |
| Free storage | `statvfs()` on recording directory |
| Logs | Fixed ring buffer |

Diagnostics UI:

- Top status line.
- Per-core CPU bars.
- Memory, battery, thermal, Wi-Fi.
- Encoder/network queues and dropped frames.
- Last N log lines, scrollable.
- Color thresholds: green/yellow/red.

Logging:

- Fixed ring buffer (e.g. 256 KiB or 4096 lines).
- Levels: error, warn, info, debug.
- Timestamps with milliseconds.
- Tag: `AndroidCam`.
- Mirror to logcat.
- Optional file in app-specific storage.
- Export via `adb pull` or a UI "share/export" action later.

### 5.9 Error handling and reconfiguration

Errors are classified:

- **Operational:** network disconnect, temporary camera busy, storage low. Handle, log, retry.
- **Configuration:** unsupported resolution/codec. Fall back deterministically.
- **Programmer error:** invalid state transition, invariant violation, out-of-bounds. Assert and abort with a clear message.

Reconfiguration state machine:

1. Stop accepting new frames.
2. Stop recording cleanly if format changes.
3. Stop the encoder and camera session.
4. Reconfigure camera/encoder.
5. Restart camera and encoder.
6. Send `STREAM_CONFIG` to the receiver.
7. Request a keyframe.
8. Resume streaming.

Bitrate-only changes and keyframe requests do not require a full restart.

### 5.10 Android 16 and rawdrawandroid risks

- `rawdrawandroid` predates Android 16. Expect patches for:
  - `targetSdkVersion 36`.
  - `android:exported="true"` on the activity.
  - 16 KB page alignment (`-Wl,-z,max-page-size=16384`) with NDK r28+.
  - Build-tools 36 / `android-36.jar`.
- If `rawdrawandroid` becomes a blocker, fall back to a minimal Gradle + CMake NativeActivity project. Keep the C core unchanged.
- If a foreground service is added, a small Java shim is required because Android services and notifications are Java APIs. Keep the shim minimal and move all pipeline logic into native code.
- Verify the S22 Ultra's actual Android version; do not assume Android 16 on both devices.

---

## 6. Linux receiver design

### 6.1 Language and dependency policy

Rust, with a strict dependency budget:

- Required: `std`, `libc`, GStreamer Rust bindings + GLib.
- Diagnostics: `crossterm` + `ratatui` (isolated to the TUI; no data-plane impact).
- Optional: `nvml-wrapper` for NVIDIA metrics; `sha2`/`hmac` if authenticated handshake is added.
- Avoid: async runtimes, web frameworks, serialization frameworks, `sysinfo`, plugin systems.

If the dependency budget becomes a problem, replace `ratatui` with custom `crossterm` widgets and replace GStreamer with a direct libavcodec + V4L2 backend. The architecture keeps those behind module boundaries.

### 6.2 CLI

Example:

```text
android-cam-recv \
  --listen 0.0.0.0:5000 \
  --device /dev/video10 \
  --width 3840 --height 2160 --fps 30 \
  --codec auto \
  --decoder auto \
  --output-format nv12 \
  --record /home/user/Videos/phonecam \
  --record-format mkv \
  --tui \
  --log-level info
```

Useful flags:

- `--listen ADDR:PORT`
- `--device PATH`
- `--width`, `--height`, `--fps`
- `--codec auto|h264|hevc`
- `--decoder auto|vaapi|nvdec|software|name`
- `--output-format nv12|yuyv`
- `--record PATH`
- `--record-format mkv|mp4|raw`
- `--tui` / `--headless`
- `--stats-interval SECONDS`
- `--log-file PATH`
- `--token TOKEN`
- `--config PATH`
- `--list-decoders`
- `--probe`

Argument parsing is explicit; no `clap` dependency in v1. Long options only; short flags are reserved for interactive use.

### 6.3 GStreamer pipeline

Video-only v1:

```text
appsrc name=src is-live=true format=time do-timestamp=false
  caps=video/x-h264,stream-format=byte-stream,alignment=au
! queue max-size-buffers=2 leaky=downstream
! h264parse
! tee name=t
t. ! queue max-size-buffers=2 leaky=downstream
   ! decodebin
   ! videoconvert
   ! video/x-raw,format=NV12
   ! v4l2sink device=/dev/video10 sync=false async=false

t. ! queue max-size-buffers=4
   ! matroskamux
   ! filesink location=...   # optional recording branch
```

For HEVC, replace `h264parse` with `h265parse` and the caps with `video/x-h265`.

Key properties:

- `appsrc is-live=true` and `format=time`.
- `do-timestamp=false`; use the sender PTS.
- Bounded `appsrc` and queues.
- `leaky=downstream` on the low-latency v4l2 branch.
- Non-leaky queue on the recording branch; if it fills, stop recording with an error.
- `v4l2sink sync=false async=false`.

Decoder selection:

| Platform | Preferred decoder | Fallback |
|---|---|---|
| Intel iGPU | `vah264dec` / `vah265dec` | `avdec_h264` / `avdec_h265` |
| NVIDIA dGPU | `nvh264dec` / `nvh265dec` | Intel VA-API or software |
| AMD | `vah264dec` / `vah265dec` | software |
| Asahi/M1 | software `avdec_h264` / `avdec_h265`; use V4L2 stateless decoder if available | 1080p or H.264 |
| Unknown | `decodebin` | software |

`decodebin` is the default auto mode. An explicit `--decoder` override is required for troubleshooting and benchmarking.

NVDEC caution: NVIDIA decoders may output GL/CUDA memory. The pipeline may need `gldownload`/`cudaconvert` before `videoconvert`/`v4l2sink`. Benchmark this path; if it is slower or unstable, default to Intel VA-API or software on hybrid laptops.

### 6.4 `v4l2loopback`

Setup:

```bash
sudo modprobe v4l2loopback \
  video_nr=10,11 \
  card_label="PhoneCam4K,PhoneCam1080p" \
  exclusive_caps=1 \
  max_width=3840 max_height=2160 \
  max_buffers=4
```

Validation:

```bash
v4l2-ctl --list-devices
v4l2-ctl --device /dev/video10 --list-formats-ext
ffplay /dev/video10
```

Design decisions:

- Default 4K device: `/dev/video10`.
- Optional 1080p device: `/dev/video11`, fed by a `videoscale` branch.
- `exclusive_caps=1` is the default because some applications require it. If an app cannot see the device, test `exclusive_caps=0`.
- Prefer NV12 to reduce bandwidth; fall back to YUYV if an app requires it.
- 4K NV12 at 30 fps is about 373 MB/s; 4K YUYV is about 498 MB/s. Keep conversion stages minimal.
- Most conferencing apps cap at 1080p. Use the 1080p device for Zoom/Meet; use the 4K device for OBS/recording.
- Flatpak applications may need `--device=all` or a portal; document the exact commands.
- PipeWire-based desktops still expose `v4l2loopback` devices; test the portal path.

If `v4l2loopback` cannot be built or loaded on Asahi's 16K-page kernel, test `akvcam` or `obs-virtual-cam`. If neither works, the fallback is to run the receiver on an x86 Linux host and use the Mac only as a client.

### 6.5 Recording

Recording is compressed, not re-encoded:

- Tap the stream after `h264parse`/`h265parse`.
- Mux to Matroska (`.mkv`) by default for crash resilience.
- Optional MP4 output for compatibility; finalize cleanly on stop.
- Optional raw `.h264`/`.h265` plus a sidecar metadata file.
- Segment long recordings with `splitmuxsink` (e.g. 10-minute segments).
- No audio in v1.

Recording failure policy:

- If the recording queue fills or disk writes fail, stop recording, keep streaming, and show a clear diagnostic error.
- Never silently drop frames into a recording.
- Check free space before starting.

File naming:

```text
phonecam_YYYYMMDD_HHMMSS_3840x2160_30_h264.mkv
```

### 6.6 Diagnostics on Linux

TUI layout:

```text
┌ android-cam-recv ────────────────────────────────────────────────┐
│ stream: 3840x2160@30 h264  bitrate: 24.8 Mbps  latency: 182 ms  │
│ state: STREAMING   record: 24.1 Mbps   dropped: 0.00%           │
├───────────────────────────────┬──────────────────────────────────┤
│ CPU  [||||||||||      ] 52%   │ Network rx 26.1 Mbps             │
│ core0 [|||||||||||||| ] 71%   │ queue 1/4                        │
│ core1 [||||||||||     ] 48%   │ RTT 12 ms                        │
│ ...                           │                                  │
│ Memory 8.2/32.0 GiB           │ GPU 34%  62°C                    │
│ Battery/AC: AC                │ Decode 8.4 ms/frame              │
├───────────────────────────────┴──────────────────────────────────┤
│ logs                                                             │
│ 12:00:01 INFO  handshake from 192.168.1.42                       │
│ 12:00:01 INFO  selected h264 3840x2160@30                        │
│ 12:00:02 WARN  appsrc queue high, dropping to keyframe           │
└──────────────────────────────────────────────────────────────────┘
```

Metrics:

- Receive FPS, decode FPS, sink FPS.
- Bitrate, frame size, keyframe interval.
- Queue depth, dropped frames, reconnects.
- Estimated latency: receive timestamp → decoded/sink timestamp, plus network RTT.
- CPU per core, memory.
- Network rx/tx, packet loss (UDP).
- GPU utilization/memory/temp:
  - NVIDIA: NVML optional.
  - Intel: sysfs `i915` counters where available.
  - AMD: sysfs `gpu_busy_percent`.
  - Asahi: whatever the kernel exposes; otherwise `n/a`.
- Decoder name and decode time.
- V4L2 device, format, width, height, FPS.
- Recording bitrate, file size, free space.
- Log ring buffer.

Keys:

- `q` quit.
- `l` cycle log level.
- `r` start/stop recording.
- `d` toggle detailed diagnostics.
- `s` reset counters.
- `p` pause/resume stream display (optional).
- `?` help.

Headless mode:

- No TUI.
- Structured log lines.
- Optional periodic stats to stderr.
- Suitable for systemd.

### 6.7 Asahi specifics

- 16K pages: validate `v4l2loopback` first; this is a go/no-go for the Asahi virtual camera.
- Do not assume hardware H.264/HEVC decode. If a V4L2 stateless decoder is available, `decodebin` may use it; otherwise software decode.
- M1 CPU can decode 4K30 H.264, but 4K30 HEVC and 4K60 will cost significant CPU. Measure and default to H.264/1080p if thermals or frame pacing suffer.
- Use NV12 output to reduce conversion bandwidth.
- A fanless MacBook Air may throttle during long 4K sessions; log thermal state and expose an automatic fallback.
- If `v4l2loopback` is unavailable, document the x86 receiver fallback rather than silently failing.

### 6.8 x86 Intel + NVIDIA specifics

- Prefer Intel VA-API for decode on hybrid laptops unless NVDEC benchmarks better.
- Ensure the correct VA-API driver is installed (`intel-media-va-driver` or `i965-va-driver`).
- Verify with `vainfo`.
- For NVIDIA, verify `nvidia-smi` and GStreamer `nvh264dec`/`nvh265dec`.
- NVDEC may require GL/CUDA download; benchmark the full path to `v4l2sink`.
- Provide `--decoder vaapi|nvdec|software|auto` for deterministic troubleshooting.
- Do not assume PRIME render offload works for video decode; test both GPUs.

---

## 7. Wire protocol

### 7.1 General rules

- Little-endian.
- Fixed-size fields; no packed structs.
- Explicit serialization/deserialization; no casting network buffers to structs.
- Every message has a fixed maximum size.
- Control messages are small and bounded.
- Data frames are length-prefixed and bounded.
- No dynamic allocation in the receive path; use a fixed frame buffer pool.
- CRC32C optional for UDP; TCP relies on its checksum.
- Version mismatch fails with a clear error.

### 7.2 Limits

| Limit | Value |
|---|---|
| `HANDSHAKE_BYTES_MAX` | 256 |
| `CONTROL_BYTES_MAX` | 4096 |
| `FRAME_BYTES_MAX` | 16 MiB |
| `FRAME_QUEUE_DEPTH_MAX` | 4 |
| `LOG_LINES_MAX` | 4096 |
| `DEVICE_NAME_BYTES_MAX` | 32 |
| `TOKEN_BYTES` | 32 |

16 MiB is deliberately generous for 4K keyframes. If a frame exceeds it, the sender drops it and requests a keyframe; the receiver treats it as a protocol error.

### 7.3 Handshake

Phone → receiver:

```text
u32 magic            0x5043414D ("PCAM")
u16 version          1
u16 type             1 (HELLO)
u64 session_id       random per connection
u8[32] token         pre-shared token, zero-padded
u8 codec             1 = H.264, 2 = HEVC
u16 width
u16 height
u8 fps
u8 rotation          0, 90, 180, 270
u32 flags            recording, diagnostics, etc.
u8[32] device_name   UTF-8, zero-padded
```

Receiver → phone:

```text
u32 magic
u16 version
u16 type             2 (HELLO_ACK)
u64 session_id
u16 width
u16 height
u8 fps
u8 codec
u32 max_bitrate_kbps
u32 output_flags
u16 error_code
u8[64] error_message
```

The receiver may reduce resolution/FPS/bitrate based on its configuration or capabilities.

### 7.4 Data frame

```text
u32 frame_bytes
u64 pts_us
u32 flags            1 = keyframe, 2 = codec config
u32 crc32c           0 if disabled
u8[frame_bytes] payload   Annex B H.264/HEVC
```

The payload is the encoder output. The receiver parses SPS/PPS and keyframes; it does not need to understand slice data.

### 7.5 Control messages

```text
u16 type
u16 length
u8[length] payload
```

Types:

| Type | Direction | Purpose |
|---|---|---|
| `PING` | receiver → phone | RTT measurement |
| `PONG` | phone → receiver | RTT response |
| `REQUEST_KEYFRAME` | receiver → phone | Ask for an IDR |
| `SET_BITRATE` | receiver → phone | Runtime bitrate change |
| `SET_FPS` | receiver → phone | FPS change (may restart) |
| `SET_RESOLUTION` | receiver → phone | Resolution change (restart) |
| `SET_CODEC` | receiver → phone | Codec change (restart) |
| `START_RECORD` | receiver → phone | Start phone-local recording |
| `STOP_RECORD` | receiver → phone | Stop phone-local recording |
| `STREAM_CONFIG` | phone → receiver | New stream configuration |
| `STATS` | both | Periodic diagnostics |
| `ERROR` | both | Fatal/non-fatal error report |

### 7.6 Reconnect and keyframes

- The phone reconnects with a new `session_id`.
- The receiver resets its parser but may keep the GStreamer pipeline if caps are unchanged.
- The phone sends SPS/PPS and requests a keyframe immediately after reconnect.
- The receiver sends `REQUEST_KEYFRAME` after any frame loss or decoder reset.
- If caps change, the receiver restarts the pipeline in a controlled `RECONFIGURING` state.

### 7.7 UDP/RTP-lite (v2)

Use TCP for control. Use UDP for data when latency matters more than perfect delivery.

Packet header:

```text
u32 frame_id
u16 packet_index
u16 packet_count
u32 frame_bytes
u64 pts_us
u32 flags
u32 crc32c
u8[1200] payload
```

Receiver behavior:

- Fixed reassembly buffer per frame.
- Drop incomplete frames.
- Request a keyframe after loss.
- Bounded jitter buffer (e.g. 30–100 ms).
- No FEC in v1 of UDP; add later if needed.

This is intentionally RTP-like without the full RTP/RTCP stack. If the project later needs internet/NAT/congestion control, move to WebRTC rather than growing a custom protocol indefinitely.

---

## 8. Diagnostics and observability

### 8.1 Android diagnostics

A 1 Hz sampler publishes an immutable snapshot. The UI never reads live counters directly.

Snapshot fields:

```text
capture_fps
encode_fps
bitrate_kbps
frame_bytes_avg
frame_bytes_max
queue_depth_encode
queue_depth_network
dropped_frames
reconnect_count
rtt_ms
cpu_percent[8]
memory_used_mb
battery_percent
battery_temp_c
thermal_max_c
wifi_rssi_dbm
wifi_link_mbps
recording_mbps
free_storage_gb
log_lines
```

Implementation notes:

- `/proc/stat` for CPU; keep previous per-core totals.
- `/proc/meminfo` for memory.
- `/sys/class/power_supply/battery/` for battery; fall back to JNI `BatteryManager`.
- `/sys/class/thermal/thermal_zone*/` for thermal; show max and a few named zones.
- Wi-Fi RSSI/link speed via JNI; if permission is unavailable, show `n/a` and do not crash.
- `statvfs()` for free space.
- Sliding 1 s window for bitrate/FPS.
- Log ring buffer is fixed; oldest entries overwritten.
- Export logs to app-specific storage; `adb pull` works without root.

### 8.2 Linux diagnostics

A 1 Hz sampler publishes a snapshot to the TUI. The TUI runs on the control plane and never touches frame buffers.

Snapshot fields:

```text
fps_receive
fps_decode
fps_sink
bitrate_kbps
queue_depth
dropped_frames
reconnect_count
latency_ms_estimate
rtt_ms
cpu_percent[cores]
memory_used_mb
net_rx_mbps
gpu_util_percent
gpu_memory_mb
gpu_temp_c
decode_time_ms
v4l2_format
v4l2_width
v4l2_height
record_mbps
free_storage_gb
log_lines
```

Implementation notes:

- `/proc/stat`, `/proc/meminfo`, `/proc/net/dev`.
- NVIDIA: NVML optional feature.
- Intel/AMD: sysfs where available; otherwise `n/a`.
- GStreamer pad probes count frames/bytes; measure receive-to-sink time for an estimate.
- Do not call external commands such as `nvidia-smi` in the hot path; use NVML or sysfs.
- TUI redraws at 1 Hz, not per frame.
- Logs are bounded and mirrored to file if configured.

### 8.3 Logs

Both sides:

- Levels: error, warn, info, debug.
- Timestamps with milliseconds.
- Fixed ring buffer.
- File output optional.
- No logging in the data plane; counters only.
- Log rotation by size or date on Linux.
- Android logcat tag `AndroidCam`.

### 8.4 What “htop-like” means

- Live, auto-refreshing.
- Per-core CPU bars.
- Memory and network.
- Process-specific resource use (our process).
- Sortable/toggleable detail panes.
- Logs visible in the same UI.
- Keyboard-driven, no mouse required.
- Works over SSH.

It does not mean process management, killing processes, or a full system monitor.

---

## 9. Recording design

### 9.1 Phone-local recording

- MediaMuxer MP4.
- Same encoded frames as the stream; no re-encode.
- Bounded muxer queue.
- Stop on storage exhaustion or muxer error.
- File in app-specific external storage.
- Optional metadata sidecar with codec, resolution, FPS, bitrate, device, orientation.

### 9.2 Linux-side recording

- Compressed recording from the parsed stream.
- Matroska default; MP4 optional.
- Segment long recordings.
- No audio.
- Recording branch is independent of the v4l2 branch.
- If recording fails, streaming continues.

### 9.3 Simultaneous stream + record

Phone:

- Encoder output is copied once into a frame pool.
- Network and muxer each hold a reference.
- If the muxer falls behind, stop recording; do not stall the encoder.
- If the network falls behind, drop non-key frames and request a keyframe; do not stall the encoder.

Linux:

- `tee` after parsing.
- v4l2 branch uses a leaky queue for low latency.
- recording branch uses a bounded non-leaky queue; failure stops recording only.

### 9.4 File size planning

| Mode | Bitrate | Per hour |
|---|---:|---:|
| 4K30 H.264 | 25 Mbps | ~11.25 GB |
| 4K30 HEVC | 15 Mbps | ~6.75 GB |
| 4K60 H.264 | 50 Mbps | ~22.5 GB |
| 4K60 HEVC | 30 Mbps | ~13.5 GB |
| 1080p30 H.264 | 6 Mbps | ~2.7 GB |

These are planning numbers; actual sizes vary with scene complexity and CBR/VBR behavior.

---

## 10. TigerStyle

TigerStyle has three values, in order: **safety, performance, experience**. The project adopts them literally.

### 10.1 Safety rules

- Explicit limits on everything: buffers, queues, loops, connections, log lines, cameras, frame sizes, retries, timeouts.
- Static allocation at startup. No allocation after initialization in the data plane.
- No recursion.
- Bounded loops. Event loops must assert that they are intentional.
- Fixed-width types (`uint32_t`, `u64`) for protocol and logic; avoid architecture-specific sizes. Use `size_t` only at libc boundaries with checked conversions.
- Assertions:
  - Assert function arguments, return values, preconditions, postconditions, and invariants.
  - Average at least two assertions per function.
  - Assert positive and negative space.
  - Split compound assertions.
  - Compile-time assertions for struct sizes and protocol constants.
- Explicit control flow. No hidden callbacks, no silent fallbacks, no “best effort” in safety-critical paths.
- Every error is handled. Operational errors are returned and logged; programmer errors assert and abort.
- No dynamic plugin systems or runtime code generation.
- Minimize interfaces; define fault models.
- 70-line function limit.
- 100-column line limit.
- 4-space indentation.
- Braces on all multi-line `if`/`for`/`while` bodies.
- Names: `snake_case`, descriptive, no abbreviations, units/qualifiers last, big-endian naming (`bitrate_kbps_max`, `frame_bytes_max`, `latency_ms_min`).
- Comments explain why and how, not what.
- Commit messages are descriptive.

### 10.2 C rules (Android)

Compiler and tooling:

```text
-std=c17
-Wall -Wextra -Werror -Wpedantic
-Wconversion -Wsign-conversion
-Wshadow -Wstrict-prototypes -Wmissing-prototypes
-Wcast-align -Wpointer-arith -Wwrite-strings -Wformat=2
-fstack-protector-strong
-D_FORTIFY_SOURCE=2
```

Debug builds add:

```text
-fsanitize=address,undefined
```

Static analysis:

- `clang-tidy`
- `scan-build`
- `cppcheck` (optional, not authoritative)

Memory:

- One startup arena or static arrays.
- Fixed frame pool with refcounts.
- Fixed log ring.
- Fixed config arrays.
- No `malloc`/`free` in camera, encoder, network, or muxer hot paths.
- Allocate at init, assert allocation success, free at shutdown.

Error handling:

- Return explicit error enums/structs.
- No `errno`-only APIs without capturing and logging the error.
- Cleanup labels are allowed for resource teardown; do not use `goto` for normal control flow.
- Every `AMediaCodec`, `ACameraDevice`, `AMediaMuxer`, and socket handle has exactly one owner and one release point.

Threading:

- Fixed threads, created at startup.
- Bounded queues between threads.
- No locks in the frame path if a single-producer/single-consumer ring can be used.
- Assert queue invariants on push/pop.
- No detached threads except the camera looper if required by the NDK; still track its lifetime.

Assertions:

- Use a project `TB_ASSERT` that is always active, not `assert()` disabled by `NDEBUG`.
- `TB_ASSERT` logs the file, line, expression, and state, then aborts.
- `static_assert` for protocol struct sizes, enum ranges, and buffer relationships.

### 10.3 Rust rules (Linux)

Crate-level attributes:

```rust
#![forbid(unsafe_code)]
#![deny(clippy::all)]
#![deny(clippy::pedantic)]
#![deny(clippy::nursery)]
#![deny(clippy::cargo)]
#![deny(missing_docs)]
```

`unsafe` is allowed only in a dedicated `ffi`/`v4l2` module with:

- A safety comment for every `unsafe` block.
- A test or a documented reason why the invariant holds.
- A narrow interface that safe code cannot misuse.

Memory:

- Allocate at startup.
- Use fixed arrays, `arrayvec`, or custom fixed-capacity buffers in the data plane.
- No `Vec` growth in the frame path.
- Bounded channels (`crossbeam-channel::bounded` or equivalent); no unbounded `mpsc`.
- No `Box`/`String`/`format!` in the data plane.
- `#[repr(C, align(64))]` for shared/cache-sensitive structs.

Errors:

- `Result<T, Error>` for operational errors.
- `assert!`/`debug_assert!` for invariants; release builds use `panic = "abort"` so assertions fail fast.
- No `unwrap()`/`expect()` in runtime code. Startup-only `expect()` is allowed with a clear message.
- No panics across FFI boundaries.
- Every error path is tested.

Threading:

- Dedicated threads with bounded channels.
- No async runtime in v1.
- Control plane may block; data plane must not.
- TUI reads snapshots, never frame buffers.

Dependencies:

- Pin versions.
- Justify each dependency in `docs/dependencies.md`.
- Prefer std and system libraries.
- No macros that hide control flow.
- No serde, no web framework, no async runtime.

### 10.4 Naming and formatting

- `snake_case` for functions, variables, files.
- Descriptive names; no abbreviations.
- Units/qualifiers last: `latency_ms_max`, not `max_latency_ms`.
- Related names should line up: `source`/`target`, `source_offset`/`target_offset`.
- Avoid aliases and duplicate state.
- Declare variables at the smallest scope.
- Keep functions under 70 lines.
- Keep lines under 100 columns.
- 4 spaces, no tabs.
- Comments are complete sentences.
- `rustfmt` for Rust; `clang-format` for C with a pinned style.

### 10.5 Testing and verification

- Unit tests for protocol, ring buffers, frame pool, config validation, state transitions.
- Property tests for parser edge cases (optional; bounded).
- Fuzzing for protocol parsers (libFuzzer for C, `cargo-fuzz` for Rust).
- AddressSanitizer/UBSan for C debug builds.
- Miri for safe Rust where practical.
- Integration test: synthetic H.264/HEVC file → receiver → v4l2loopback.
- Packet-loss test with `tc netem`.
- Soak test: 60 minutes of 4K30 stream + record.
- Device matrix test: S22 Ultra, S24+, x86 Intel/NVIDIA, Asahi.
- Compatibility test: OBS, Zoom, Meet, Chrome, Discord, `ffplay`.
- No merge with failing warnings, clippy, or tests.

### 10.6 Dependency budget

| Dependency | Scope | Justification |
|---|---|---|
| GStreamer + GLib | Linux core | Adaptive decode, muxing, v4l2sink; replacing it means writing a full media pipeline |
| libc | Linux/Android FFI | Required for V4L2, sockets, NDK |
| crossterm + ratatui | Linux TUI only | htop-like diagnostics; isolated from data plane |
| nvml-wrapper | Linux optional | NVIDIA GPU metrics; feature-gated |
| sha2/hmac | Linux optional | Authenticated handshake; feature-gated |
| Android NDK libs | Android | Camera2, MediaCodec, MediaMuxer, EGL, log |

No dependency is allowed in the frame path without a written justification.

---

## 11. Performance budgets and back-of-envelope

### 11.1 Bandwidth

| Stream | Bitrate | Bytes/s |
|---|---:|---:|
| 4K30 H.264 | 25 Mbps | ~3.1 MB/s |
| 4K30 HEVC | 15 Mbps | ~1.9 MB/s |
| 4K60 H.264 | 50 Mbps | ~6.3 MB/s |
| 4K60 HEVC | 30 Mbps | ~3.8 MB/s |
| 1080p30 H.264 | 6 Mbps | ~0.75 MB/s |

Wi-Fi 5/6 real throughput is far above these numbers. The problem is latency, jitter, retransmission, and power save, not raw bandwidth.

### 11.2 Raw frame bandwidth

| Format | Frame size | At 30 fps |
|---|---:|---:|
| 4K NV12 | 12.44 MB | ~373 MB/s |
| 4K YUYV | 16.59 MB | ~498 MB/s |
| 1080p NV12 | 3.11 MB | ~93 MB/s |
| 1080p YUYV | 4.15 MB | ~124 MB/s |

Use NV12 on the Linux side where possible. Avoid extra `videoconvert` stages at 4K.

### 11.3 Latency budget

Rough 4K30 budget on a clean 5 GHz LAN:

| Stage | Budget |
|---|---:|
| Camera exposure/frame | 33 ms |
| Hardware encode | 33–66 ms |
| Network + jitter | 10–50 ms |
| Receiver queue | 0–50 ms |
| Decode | 10–30 ms |
| Convert + v4l2sink | 10–30 ms |
| **Total** | **~126–309 ms** |

Targets:

- 1080p30: ≤150 ms end-to-end.
- 4K30: ≤250 ms end-to-end on a clean 5 GHz LAN.
- 4K60: ≤300 ms experimental.

Measure with a physical clock/clap test and with receive-to-sink timestamps. Do not trust only network RTT.

### 11.4 CPU and memory

- Android: hardware encode; CPU should be dominated by camera/network, not encoding. Target < 25% CPU on a big core set at 4K30.
- x86 with VA-API/NVDEC: decode should be well under one core; conversion and v4l2loopback dominate.
- Asahi software decode: measure; 4K30 H.264 may use multiple cores; 4K30 HEVC and 4K60 are heavier.
- Memory: fixed frame pool on Android (e.g. 8 × 16 MiB worst case = 128 MiB; tune to 4 × 8 MiB = 32 MiB if keyframes allow). Linux: fixed receive/reassembly buffers, GStreamer internal buffers.
- No unbounded growth. Soak tests must show flat memory.

### 11.5 Thermal

- 4K30 + Wi-Fi + charging is a sustained thermal load.
- Monitor battery/skin/CPU/GPU temperatures.
- Auto-fallback policy:
  - If thermal is critical or dropped frames exceed a threshold for N seconds, drop to 4K30, then 1080p60, then 1080p30.
  - Notify the user in diagnostics and via control message.
- Do not silently change resolution; log and display it.

---

## 12. Security

v1 is LAN-only:

- Bind the receiver to a specific LAN interface or `0.0.0.0` with firewall rules.
- Require a pre-shared token in the handshake.
- Use a random `session_id` per connection.
- Constant-time token comparison.
- Reject oversized/malformed messages before allocation.
- Never expose the port to the internet.
- Do not log the token.

v2 options:

- HMAC-SHA256 challenge-response to avoid sending the token in clear.
- TLS with a self-signed certificate and pinned fingerprint.
- Per-device tokens and revocation.

HEVC licensing: personal use is one thing; distribution may require patent licensing. Document this if the app is shared.

---

## 13. Testing and validation

### 13.1 Unit tests

- Protocol serialization/deserialization, including malformed and truncated messages.
- Frame pool refcounts and exhaustion.
- Ring buffer wraparound.
- Config parsing/validation.
- State machine transitions, including invalid transitions.
- Bitrate/FPS sliding windows.
- Log ring buffer bounds.

### 13.2 Integration tests

- Synthetic H.264/HEVC file → receiver → `v4l2loopback` → `ffplay`.
- Handshake, stream, keyframe request, reconnect.
- Recording start/stop, file playable.
- Packet-loss simulation with `tc netem`.
- Resolution/codec reconfiguration.
- 4K and 1080p virtual camera devices.

### 13.3 Device matrix

| Device | OS | Role | Tests |
|---|---|---|---|
| Galaxy S22 Ultra | Android 16 (verify) | Sender | 4K30 H.264/HEVC, 4K60 experimental, thermal, recording |
| Galaxy S24+ | Android 16 | Sender | Same |
| x86 laptop | Ubuntu/Fedora/Arch | Receiver | Intel VA-API, NVIDIA NVDEC, software, 4K/1080p |
| Apple M1 | Asahi | Receiver | software decode, v4l2loopback, 4K/1080p, thermal |
| Any | — | Compatibility | OBS, Zoom, Meet, Chrome, Discord, ffplay |

### 13.4 Acceptance criteria

- 4K30 H.264 and HEVC from both phones to x86 and Asahi.
- 4K virtual camera visible in OBS; 1080p visible in Zoom/Meet.
- 4K60 experimental works on at least one phone for 10 minutes without frame pacing failure; otherwise documented as unsupported.
- 4K30 latency ≤250 ms on clean 5 GHz; 1080p30 ≤150 ms.
- Dropped frames ≤0.1% on clean LAN over 10 minutes.
- Reconnect ≤2 s after Wi-Fi interruption.
- 60-minute stream + record soak with flat memory and no crash.
- Recording playable and duration matches.
- Diagnostics show metrics and logs; logs export.
- C warnings clean; Rust clippy/fmt clean; tests pass.
- No unbounded queues or allocations in the data plane.

---

## 14. Risks and mitigations

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Samsung does not expose 4K/4K60 to third-party Camera2 | Medium | High | M0 capability probe; fallback 1080p; HEVC; document per-device support |
| 4K H.264 encoder unavailable | Medium | Medium | HEVC fallback; 1080p H.264 fallback |
| 4K60 thermal throttling | High | Medium | Default 4K30; experimental 4K60; auto-fallback |
| rawdrawandroid incompatible with Android 16/16 KB pages | Medium | High | Patch/fork; fallback to minimal Gradle+CMake NativeActivity |
| Asahi `v4l2loopback` fails on 16K pages | Medium | High | Test M0; `akvcam`/`obs-virtual-cam`; x86 receiver fallback |
| Asahi software HEVC 4K too slow | Medium | Medium | H.264/1080p default; hardware decoder if available; thermal monitoring |
| Wi-Fi jitter/stalls at 4K | High | Medium | 5/6 GHz; TCP v1; UDP/RTP-lite v2; bounded queues; keyframe requests |
| NVIDIA NVDEC/GStreamer integration complexity | Medium | Medium | Intel VA-API/software fallback; explicit decoder flag; benchmark |
| Flatpak apps cannot see v4l2loopback | Medium | Medium | Document `--device=all`/portal; test |
| 4K virtual camera rejected by conferencing apps | High | Medium | 1080p scaled device; per-app documentation |
| Recording corruption on crash | Medium | Medium | MKV on Linux; MP4 on phone; clean stop; segmenting |
| HEVC patent/licensing for distribution | Low (personal) | High (distribution) | Document; keep H.264 default; legal review if distributed |
| Token sent in clear on LAN | Low | Medium | LAN-only; HMAC/TLS in v2 |
| Phone foreground service restrictions | Medium | Medium | v1 screen-on; v2 service started from visible activity; notification |

---

## 15. Milestones

Estimates assume one experienced developer and include testing/documentation, not just coding.

### M0 — Feasibility and baselines (2–3 days)

- Wireless ADB + scrcpy camera at 4K on S22 Ultra and S24+.
- `scrcpy --list-camera-sizes`, `--list-encoders`; record supported 4K/4K60 codecs.
- `v4l2loopback` at 4K on x86 and Asahi; test `ffplay`, OBS, Zoom.
- Measure Asahi software decode CPU at 4K30 H.264/HEVC.
- Decide whether 4K60 is viable.
- Write results to `docs/performance.md`.

Exit criteria: clear go/no-go for 4K, HEVC, 4K60, Asahi virtual camera.

### M1 — Skeleton and local pipeline (4–5 days)

- Android C app builds on Android 16; camera permission works.
- Camera2 → MediaCodec → `.h264`/`.h265` file at 1080p and 4K.
- Linux Rust receiver reads a file and feeds `v4l2loopback`.
- Diagnostics skeleton: 1 Hz CPU/memory/log snapshot.
- TigerStyle scaffolding: compiler flags, lints, assertions, fixed buffers.

Exit criteria: recorded 4K file plays; file → virtual camera works; no dynamic allocation in hot path.

### M2 — Live 4K30 TCP (5–7 days)

- Handshake, framed TCP, SPS/PPS, keyframes.
- Phone connects to Linux over Wi-Fi; 4K30 H.264 live.
- Reconnect and keyframe-on-join.
- Basic latency measurement.
- Bounded frame pool and send queue.

Exit criteria: 4K30 live for 10 minutes, dropped frames ≤0.1%, reconnect ≤2 s.

### M3 — Recording and toggles (4–6 days)

- Phone-local MP4 recording.
- Linux compressed MKV recording.
- Settings UI and CLI.
- Runtime bitrate/keyframe; full reconfiguration for resolution/codec/FPS.
- 4K + 1080p virtual camera devices.

Exit criteria: simultaneous 4K30 stream + record for 30 minutes; toggles work without crashes; files play.

### M4 — Diagnostics (3–4 days)

- Android overlay with CPU/memory/battery/thermal/Wi-Fi/encoder/network/logs.
- Linux htop-like TUI with per-core CPU, GPU, decoder, queues, logs.
- Log export and file logging.
- Headless mode.

Exit criteria: diagnostics usable over SSH; metrics match `top`/`nvidia-smi` within reasonable tolerance; no data-plane impact.

### M5 — HEVC, 4K60, platform matrix (4–6 days)

- HEVC encode/decode on both phones.
- 4K60 experimental mode.
- Decoder selection: Intel VA-API, NVIDIA NVDEC, software.
- Asahi tuning and fallbacks.
- 4K/1080p compatibility matrix.

Exit criteria: HEVC 4K30 stable; 4K60 documented; Asahi 4K30 stable at acceptable frame pacing.

### M6 — Hardening, tests, documentation (5–7 days)

- Fuzzing, sanitizers, unit/integration tests.
- 60-minute soak, thermal logs.
- Packet-loss tests.
- Troubleshooting docs, build docs, protocol spec.
- Packaging and service examples.

Exit criteria: acceptance criteria met; no known safety/performance blockers.

**Total estimate:** ~27–38 developer-days, roughly 5–8 weeks for one person including validation.

---

## 16. Repository layout

```text
android-cam-pc-stream/
├── design-doc.md
├── README.md
├── docs/
│   ├── protocol.md
│   ├── performance.md
│   ├── troubleshooting.md
│   ├── dependencies.md
│   └── tigerstyle.md
├── android/
│   ├── Makefile
│   ├── AndroidManifest.xml
│   ├── jni/
│   │   ├── main.c
│   │   ├── app.c
│   │   ├── app.h
│   │   ├── camera.c
│   │   ├── camera.h
│   │   ├── encoder.c
│   │   ├── encoder.h
│   │   ├── muxer.c
│   │   ├── muxer.h
│   │   ├── net.c
│   │   ├── net.h
│   │   ├── protocol.c
│   │   ├── protocol.h
│   │   ├── frame_pool.c
│   │   ├── frame_pool.h
│   │   ├── diag.c
│   │   ├── diag.h
│   │   ├── ui.c
│   │   ├── ui.h
│   │   ├── config.c
│   │   ├── config.h
│   │   ├── log.c
│   │   ├── log.h
│   │   ├── ring_buffer.c
│   │   └── ring_buffer.h
│   └── tests/
├── linux/
│   ├── Cargo.toml
│   ├── src/
│   │   ├── main.rs
│   │   ├── cli.rs
│   │   ├── config.rs
│   │   ├── state.rs
│   │   ├── net/
│   │   │   ├── mod.rs
│   │   │   ├── protocol.rs
│   │   │   ├── reader.rs
│   │   │   └── control.rs
│   │   ├── pipeline/
│   │   │   ├── mod.rs
│   │   │   └── gst.rs
│   │   ├── v4l2.rs
│   │   ├── record.rs
│   │   ├── diag/
│   │   │   ├── mod.rs
│   │   │   ├── metrics.rs
│   │   │   └── tui.rs
│   │   ├── log.rs
│   │   └── ring_buffer.rs
│   └── tests/
├── scripts/
│   ├── setup-v4l2loopback.sh
│   ├── wireless-adb.sh
│   ├── run-receiver.sh
│   └── benchmark-latency.sh
└── tests/
    ├── protocol/
    └── fixtures/
```

No source files exist yet; this layout is the implementation target.

---

## 17. Build and run sketches

These are planning commands, not implemented scripts.

### 17.1 Android

```bash
# Prerequisites: JDK, Android SDK build-tools 36, NDK r28+, adb
cd android
make keystore
make push run
```

Expected build properties:

```text
APPNAME=androidcam
PACKAGENAME=dev.local.androidcam
minSdkVersion=26
targetSdkVersion=36
compileSdk=36
```

Linker:

```text
-Wl,-z,max-page-size=16384
```

Libraries:

```text
-landroid -llog -lcamera2ndk -lmediandk -lEGL -lGLESv3
```

### 17.2 Linux

```bash
cd linux
cargo build --release
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

Run:

```bash
sudo modprobe v4l2loopback video_nr=10,11 \
  card_label="PhoneCam4K,PhoneCam1080p" \
  exclusive_caps=1 max_width=3840 max_height=2160 max_buffers=4

./target/release/android-cam-recv \
  --listen 0.0.0.0:5000 \
  --device /dev/video10 \
  --width 3840 --height 2160 --fps 30 \
  --codec auto --decoder auto \
  --tui
```

### 17.3 scrcpy baseline

```bash
# Wireless ADB: pair once, then connect.
adb pair PHONE_IP:PAIR_PORT
adb connect PHONE_IP:5555

scrcpy --list-camera-sizes
scrcpy --list-encoders

scrcpy --video-source=camera \
       --camera-size=3840x2160 --camera-fps=30 \
       --video-bit-rate=25M \
       --v4l2-sink=/dev/video10 \
       --no-playback --no-audio
```

If scrcpy cannot do 4K, the custom app likely cannot either. This is a required M0 test.

### 17.4 GStreamer smoke test

```bash
gst-launch-1.0 -v \
  videotestsrc is-live=true \
  ! video/x-raw,width=3840,height=2160,framerate=30/1 \
  ! videoconvert \
  ! video/x-raw,format=NV12 \
  ! v4l2sink device=/dev/video10 sync=false async=false
```

---

## 18. Open questions and decisions still needed

1. **4K60 guarantee:** The plan treats 4K60 as experimental. If it must be guaranteed on both phones, M0 must prove encoder support and 30-minute thermal stability.
2. **Default recording location:** Phone-local recording is the default for reliability; Linux-side recording is optional. Confirm this is acceptable.
3. **Front camera:** Include as a toggle, but 4K support on the front camera may be limited. Default to the back camera.
4. **Authentication:** v1 uses a pre-shared token in clear over LAN. Is that sufficient, or should HMAC be in v1?
5. **Discovery:** Manual host/port in v1; mDNS/QR in v2. Confirm.
6. **Virtual camera defaults:** 4K on `/dev/video10`, 1080p on `/dev/video11`. Confirm device numbers and app targets.
7. **Android foreground service:** v1 keeps the screen on; v2 adds a service for screen-off. Confirm whether screen-off is required for the first usable version.
8. **Asahi fallback:** If `v4l2loopback` fails on 16K pages, is running the receiver on x86 acceptable, or must Asahi be self-contained?
9. **HEVC default:** H.264 default for compatibility; HEVC toggle. Confirm.
10. **Phone orientation:** Recommend landscape with `rotation=0` for best 4K performance. Confirm the intended physical setup.

---

## 19. Appendix: why not Zig

Zig was the initial preference. It remains an excellent fit for TigerStyle, but the Android ecosystem pushes the project toward C:

- `rawdrawandroid` is C and its build system is NDK/Makefile-based.
- Camera2, MediaCodec, MediaMuxer, EGL, and JNI are C APIs.
- C is the best-supported path for Android native camera/encoder work.
- Rust on Android is viable via `cargo-ndk`, but adds JNI/build complexity without improving the camera path.

On Linux, Rust is chosen over C for memory safety in protocol parsing and for a safer TUI/network stack. TigerStyle is enforced through strict lints, fixed buffers, bounded channels, and no-allocation data planes.

If a future rewrite is desired, Zig could replace the Linux receiver core while keeping the same protocol and GStreamer/v4l2 boundaries. That is not part of v1.

---

## 20. Appendix: references and prior art

- `rawdraw` / `rawdrawandroid` — minimal C Android app scaffolding.
- Android NDK Camera2 — `camera/NdkCameraManager.h`, `NdkCameraDevice.h`, `NdkCaptureRequest.h`, `NdkCameraCaptureSession.h`.
- Android NDK MediaCodec — `media/NdkMediaCodec.h`, `NdkMediaFormat.h`.
- Android NDK MediaMuxer — `media/NdkMediaMuxer.h`.
- GStreamer — `appsrc`, `h264parse`, `h265parse`, `decodebin`, `videoconvert`, `v4l2sink`, `matroskamux`, `splitmuxsink`.
- `v4l2loopback` — Linux virtual video device.
- scrcpy camera + V4L2 sink — baseline for 4K feasibility.
- TigerStyle — TigerBeetle's engineering methodology: safety, performance, experience.
- NASA Power of Ten rules — bounded loops, assertions, static allocation, simple control flow.

---

**End of design document. Implementation has not started.**
