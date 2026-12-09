# Plan: Android Camera2 POC on rawdrawandroid

- **Date:** 2026-12-09
- **Status:** implementing
- **Device:** Samsung Galaxy S22 Ultra, Android 16
- **Targets:** Android 16 (API 36) and Android 17 (API 37)

## Goal

Prove that a rawdrawandroid NativeActivity can request the camera permission,
open a Camera2 NDK device, stream frames into an `AImageReader`, and show live
camera statistics (and a small grayscale preview) on screen. This is the first
Android sender milestone: no encoding, networking, or recording yet.

## Scope

In scope:

- Fetch `rawdrawandroid` and its `rawdraw` submodule at pinned commits (gitignored, cloned by `build_app.sh` when missing).
- Build an arm64-v8a APK with the NDK, targeting API 36 by default and API 37
  with `make ANDROIDTARGET=37`.
- Runtime camera permission request and poll.
- Camera2 NDK open, capture session, repeating request, `AImageReader`
  (`YUV_420_888`) frame acquisition.
- On-screen status plus a 160x90 luminance preview.
- Suspend/resume handling: close the camera when the activity pauses, reopen on
  resume.

Out of scope:

- MediaCodec encoding, TCP streaming, recording, audio, front/back switching.
- A polished UI or settings persistence.
- Android 17 on-device validation (no Android 17 device available).

## Verified toolchain

Checked on 2026-12-09:

- `ANDROID_HOME=/home/tcsc/Android/Sdk`
- SDK platforms: `android-36` and `android-37.0` installed with the F-Droid
  `sdkmanager` from <https://gitlab.com/fdroid/sdkmanager>.
- Build tools: `37.0.0` (only `34.0.0` was present before).
- NDK: `30.0.16248370` (the previous `ndk/27.1.12297006` directory was an empty
  stub). Its sysroot has API 21 through 37 and `libcamera2ndk.so` for arm64.
- JDK 21 at `/usr/local/jdk-21`; `adb` on `PATH`.
- `adb devices` showed no attached device at planning time, so on-device
  validation is pending until the S22 Ultra is connected.

## Layout

```text
android/
  Makefile                     # app config; includes rawdrawandroid/Makefile
  AndroidManifest.xml.template # camera permission, exported NativeActivity
  main.c                       # rawdraw UI loop, permission handling
  camera_poc.c / camera_poc.h  # Camera2 NDK + AImageReader state machine
  Sources/res/mipmap/icon.png
  Sources/assets/asset.txt
  third_party/rawdrawandroid/  # gitignored, fetched by build_app.sh; see UPSTREAM.md
```

Only arm64-v8a is built: the S22 Ultra is arm64 and it keeps the loop short.

## Steps

1. Fetch rawdrawandroid (`2220ef4`) and rawdraw (`94cdc31`) into
   `android/third_party/rawdrawandroid` via `build_app.sh`; the directory is
   gitignored and the pins are recorded in `android/third_party/UPSTREAM.md`.
2. Add the app Makefile with `ANDROIDVERSION=36`, `ANDROIDTARGET ?= 36`,
   Camera2 libraries (`-lcamera2ndk -lmediandk`), and explicit 16 KB page
   alignment (`-Wl,-z,max-page-size=16384`).
3. Add the manifest with `CAMERA`, `android:exported="true"`, and the NativeActivity.
4. Implement `camera_poc.c`: pick the back camera, choose a supported
   `YUV_420_888` size, open the device, configure the session, poll images, and
   expose a small status snapshot.
5. Implement `main.c`: rawdraw setup, permission request/poll, status text,
   preview, and suspend/resume teardown.
6. Build both target variants and fix compile/link errors.
7. Install and run on the S22 Ultra once it is connected.

## Validation plan

### Build

```bash
cd android
make clean && make                     # targetSdk 36
make clean && make ANDROIDTARGET=37     # targetSdk 37
```

Pass: `androidcam.apk` is produced with no compiler warnings/errors.

### APK inspection (host, no device)

```bash
aapt dump badging androidcam.apk | grep -E 'package|sdkVersion|targetSdkVersion|uses-permission|native-code'
unzip -l androidcam.apk | grep -E 'lib/arm64-v8a|AndroidManifest'
readelf -lW makecapk/lib/arm64-v8a/libandroidcam.so | grep LOAD
```

Pass:

- package `org.tcsc.androidcam`, `targetSdkVersion` 36 (or 37 for the variant).
- `uses-permission: android.permission.CAMERA`.
- `native-code: 'arm64-v8a'`.
- Every `LOAD` segment is aligned to at least `0x4000` (16 KB).

### On-device

```bash
adb devices
adb install -r androidcam.apk
adb shell am start -n org.tcsc.androidcam/android.app.NativeActivity
adb logcat -s AndroidCam:V
```

Pass:

- The permission dialog appears; after granting, the screen shows the camera
  id, selected resolution, increasing frame count, and a live preview.
- logcat shows the same state transitions with tag `AndroidCam`.
- No `UnsatisfiedLinkError`, `FATAL EXCEPTION`, or Camera2 error.

Negative checks:

- Deny the permission: UI reports denied and does not crash.
- Open the camera in another app, then run this app: UI reports the Camera2
  error instead of crashing.
- Press home and return: camera closes on pause and reopens on resume.

### Android 17

On-device validation is deferred until an Android 17 device is available. The
API 37 variant is validated by build + `aapt dump badging` only.

## Results (2026-12-09)

Host-side validation passed:

- `make NDK=$ANDROID_HOME/ndk/30.0.16248370` produced `android/androidcam.apk`.
- `aapt dump badging`: package `org.tcsc.androidcam`, `targetSdkVersion:'36'`,
  `uses-permission: android.permission.CAMERA`, `native-code: 'arm64-v8a'`.
- `make ANDROIDTARGET=37` produced `targetSdkVersion:'37'`.
- Every `LOAD` segment in `libandroidcam.so` is aligned to `0x4000` (16 KB).
- `readelf -d` shows `libcamera2ndk.so` and `libmediandk.so` as `NEEDED`.

Deviation from the plan: the upstream rawdrawandroid manifest rule hardcodes
`minSdkVersion=22` (it passes `ANDROIDVERSION=22` to `envsubst`), even though
the native code is compiled for API 36. The POC accepts that for now; the
target SDK is still 36/37 as required.

On-device validation is pending: `adb devices` showed no attached device, so
the APK has not been installed or run on the S22 Ultra yet.

## Risks and open questions

- Samsung may expose many stream configurations; the POC picks a supported
  YUV size at runtime rather than assuming 4K.
- `AImageReader` buffer starvation if the render loop stalls; use `maxImages=4`
  and `acquireLatestImage`, never `acquireNextImage` in the UI loop.
- NativeActivity and camera lifecycle can race on suspend; keep teardown
  idempotent and null every handle.
- rawdrawandroid predates API 36/37; `android:exported` and 16 KB alignment are
  the known required patches. More manifest/aapt fixes may appear during build.
