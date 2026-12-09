# Plan: Camera selection and pro-style controls

- **Date:** 2026-12-09
- **Status:** implementing
- **Device:** Samsung Galaxy S22 Ultra, Android 16 (API 36)
- **Depends on:** `docs/plans/2026-12-09-android-camera2-rawdraw-poc.md`

## Goal

Turn the Camera2 POC into something usable for real shooting experiments:
choose which camera to open and adjust focus, exposure, ISO, shutter, and
white balance from on-screen buttons.

## Scope

In scope:

- Enumerate all camera IDs and their lens facing; switch camera with `[<]`/`[>]`.
- Focus: cycle the camera's supported AF modes, plus manual focus distance
  `[-]`/`[+]` when AF is off.
- Exposure: toggle AE auto/manual; EV `[-]`/`[+]` in auto; ISO and shutter
  `[-]`/`[+]` in manual.
- White balance: cycle the camera's supported AWB modes with `[<]`/`[>]`.
- Touch buttons drawn with rawdraw; values shown live.
- Reapply the repeating request after each change; no pipeline restart.

Out of scope (later):

- Persisting settings, sliders/drag gestures, zoom, torch, RAW capture.
- Per-device tuning tables; values come from Camera2 metadata at runtime.

## Design

- `camera_poc.c` owns the camera and a `CameraControls` block loaded from
  `ACameraMetadata` when a camera opens.
- The request is mutated with `ACaptureRequest_setEntry_*` and re-submitted
  with `ACameraCaptureSession_setRepeatingRequest`.
- `camera_poc.h` exposes actions (`select_next`, `cycle_focus`, `adjust_ev`,
  ...) and a status snapshot with the current mode names and ranges.
- `main.c` draws rows of buttons, stores their rectangles, and dispatches a
  tap from `HandleButton` to the matching action.
- Camera switch = stop current handles, advance index, start again.

## Guardrails

- Device access goes through `tools/device.sh`, which requires exactly one
  connected device and checks `ro.product.model == SM-S908E`. It exposes no
  arbitrary shell command.
- No root, remount, flashing, `settings put`, `appops`, or uninstall/clear of
  anything except our own package. The app declares only `CAMERA`.
- Camera objects have one owner and one teardown path (`release_handles`);
  teardown is idempotent and nulls every handle.
- Fixed bounds: `FRAME_QUEUE_MAX`, `CAMERA_COUNT_MAX`, `MODE_COUNT_MAX`,
  `STREAM_*_MAX`, and the preview buffer are compile-time constants with
  static assertions.
- `CAM_ASSERT` is always active for programmer errors (bad indices, impossible
  sizes); operational errors are logged and shown in the UI instead.
- Preview reads are bounds-checked against each plane's length and stride.
- The build enables stack protector, `_FORTIFY_SOURCE=2`, and treats implicit
  declarations, incompatible pointer types, int conversions, and missing
  returns as errors.
- Only three stream sizes are attempted before giving up; there is no retry
  loop that can hammer the camera service.

## Validation plan

Build and inspect:

```bash
cd android
./generate_compile_commands.py
make NDK="$ANDROID_HOME/ndk/30.0.16248370"
aapt dump badging androidcam.apk | grep -E 'package|targetSdkVersion'
```

On the S22 Ultra:

```bash
adb install -r androidcam.apk
adb logcat -c
adb shell am start -n org.tcsc.androidcam/android.app.NativeActivity
adb logcat -d -s AndroidCam:V
```

Pass criteria:

- Stream starts and frames keep increasing after every control change.
- Tapping camera `[>]` logs a new camera id and reopens at a supported size.
- Tapping focus/exposure/WB buttons logs the applied mode/value.
- ISO/shutter buttons change the displayed value only in manual AE.
- No crash, no camera disconnect, and the preview stays live.
- Automated taps use `adb shell input tap X Y` on the button centers shown in
  the screenshot.

Negative checks:

- A control the camera does not support is hidden or shown as `n/a`.
- Switching cameras while streaming does not leak the old session (logcat
  shows one stop followed by one start).

## Results (2026-12-09)

Passed on the S22 Ultra:

- Back camera streams at 4K (`3840x2160`, the highest YUV size at or below
  the 4K cap); front camera at `3648x2048`. The old 1280x720 cap is gone.
- The viewfinder now fills the area below the controls: 720x960 preview
  (YUV-to-RGB, rotation from sensor orientation, centre-cropped to the display
  aspect) uploaded as a texture and drawn at 1080x1440. Conversion measured
  at roughly 10-16 ms per 4K frame.
- Camera `[>]`/`[<]` switched back -> front -> back without a crash.
- Focus mode cycled to `continuous picture`; EV changed; AE toggled to
  manual; ISO and shutter changed; white balance cycled to `incandescent`.
- Buttons that are not applicable (focus +/- outside manual focus) log
  action 0 and do nothing.
- After `revoke-camera`, the app requested the permission and continued once
  granted, with no exception in logcat.
- `tools/device.sh` performed install/start/stop/tap/screenshot/logs on the
  expected `SM-S908E`.

Colour and rendering bugs found and fixed:

- The red screen was a colour-order bug: rawdraw uses `0xRRGGBBAA`, so
  `0xFF101010` was red. The background is now `0x101010FF`.
- The camera image was red-tinted because rawdraw's blit shader swizzles
  texels with `.wzyx`; texture memory must be ABGR bytes (uint32 value
  `0xRRGGBBAA`), not RGBA bytes. The preview now packs `0xRRGGBBAA`.
- Camera YUV output reaches Y=255, so the conversion uses full-range BT.601
  instead of the limited-range `(Y-16)*1.164` form.
- Uploading the preview with `glTexImage2D` every frame crashed the Adreno
  driver (SIGSEGV). The texture is now created once and updated with
  `glTexSubImage2D`; the process stays up and the camera keeps streaming.

Guardrails added with this work:

- `tools/device.sh` allowlists device operations, requires exactly one
  `SM-S908E`, and has no arbitrary shell.
- `CAM_ASSERT` invariants, compile-time size checks, plane bounds checks, and
  idempotent camera teardown.
- Hardening flags in the Makefile (stack protector, `_FORTIFY_SOURCE=2`,
  errors for implicit declarations/incompatible pointers/int conversions).
- The manifest declares only `CAMERA`; the app writes nothing outside its
  sandbox.

## Follow-up: disabled ISO/shutter/focus buttons

The ISO/shutter buttons were only enabled after AE was already manual, and
focus `-`/`+` only after AF was already off, which made them look dead.

Plan: enable ISO/shutter whenever the camera exposes manual exposure, and
enable focus `-`/`+` whenever manual focus distance is supported. Pressing
them now switches to manual AE or manual AF first, then applies the change.
The AE button still toggles back to auto.

Validation: build, install, grant camera, then tap ISO `+`, shutter `+`, and
focus `+` while the app is in auto modes. Each tap must log the automatic
switch to manual plus the new value, the displayed mode must change to
`manual`, and frames must keep flowing.
