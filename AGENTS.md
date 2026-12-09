# AGENTS.md

## Project

`android-cam-pc-stream` turns an Android phone into a wireless 4K camera for
Linux, exposed as a V4L2 webcam. Two applications are planned:

- **Android sender** (C17 + `rawdrawandroid`, Camera2, MediaCodec) — not implemented in this repo yet.
- **Linux receiver** (Rust + GStreamer + `v4l2loopback`) — the only code that exists, under `linux/`.

Sources of truth:

- `docs/design-doc.md` — full design. It is a draft; its "implementation has not started" status is stale and does not describe the committed Rust code.
- `docs/protocol.md` — normative v1 wire protocol. Where it differs from design doc section 7, `docs/protocol.md` wins.

## Repository state

- No README, Makefile, workspace, or CI. `linux/` is a single crate (`android-cam-recv`, edition 2024, `rust-version = 1.85`), run all commands from there.
- The receiver at HEAD (`16aad55`) is work in progress and **does not compile**, including its unit tests. Establish the baseline with `cargo build` before assuming your change broke something.
- If `linux/` or `docs/protocol.md` is absent from the working tree, it is still in git history (`git ls-tree HEAD`). Restore committed files with `git restore linux docs/protocol.md` instead of reimplementing from the design doc; confirm with the user if the deletion looks intentional.
- The default build has no GStreamer dependency and uses the null pipeline backend (`pipeline/null.rs`). `--features gstreamer` needs system GStreamer development files, and `pipeline/mod.rs` declares a `pipeline::gst` module that is not committed, so the feature cannot build as-is.

## Required workflow for new work

Every new feature, PoC, or non-trivial fix follows this order:

1. Write a plan document under `docs/plans/` (goal, scope, steps, risks, open questions).
2. Include a validation plan in the same document: exact build command, install/run command, device or host prerequisites, and the observable result that proves success.
3. Validate the plan against the current repo, toolchain, and device constraints (check versions and paths now, do not assume).
4. Only then start implementing. Update the plan with results and deviations as you go.

Small typo or one-line fixes do not need a plan; anything that adds code or changes behavior does.

## Android toolchain

- Target both Android 16 (API 36) and Android 17 (API 37.x). The SDK is at `$ANDROID_HOME` (`/home/tcsc/Android/Sdk`).
- Use the F-Droid `sdkmanager` from <https://gitlab.com/fdroid/sdkmanager> for every SDK/NDK package install. Do **not** download or use Google's `sdkmanager`/`cmdline-tools`; the F-Droid tool verifies SHA-256 checksums from a signed transparency log. Invoke it as `python3 sdkmanager.py --sdk_root="$ANDROID_HOME" ...`.
- `rawdrawandroid`/`rawdraw` are third-party and gitignored. `build_app.sh` clones the pinned revisions into `android/third_party/rawdrawandroid/` when missing; see `android/third_party/UPSTREAM.md`. Do not commit or edit that directory.
- `adb` is on `PATH`; the Android POC is tested on a Samsung Galaxy S22 Ultra (`SM-S908E`) running Android 16. Confirm the device is attached with `adb devices` before claiming an install/run test passed.
- Use `tools/device.sh` for device work (`status`, `install`, `start`, `stop`, `logs`, `tap`, `screenshot`, `uninstall`, `grant-camera`, `revoke-camera`). It refuses to act unless exactly one device is connected and its model matches; there is deliberately no arbitrary `adb shell`.

## Device safety

The phone is a real daily-use device, not a test rig. Never run `adb root`,
`adb remount`, `fastboot`, flashing/partition commands, `pm uninstall` or
`pm clear` on system or third-party packages, `settings put`, `appops set`,
or anything that writes outside `org.tcsc.androidcam`'s sandbox. Do not change
developer options, permissions of other apps, or system properties. The POC
declares only the `CAMERA` permission and must not request storage, overlay,
or foreground-service access without an explicit design decision.

If a device operation is not covered by `tools/device.sh`, stop and ask the
user instead of improvising an `adb shell` command. If the device misbehaves,
disconnect and ask; do not attempt repairs.

## Commands

From `linux/`:

```bash
cargo build                 # default features, no GStreamer
cargo test                  # inline #[cfg(test)] unit tests; currently fails to compile
cargo clippy --all-targets   # clippy::all and clippy::pedantic are denied in Cargo.toml
cargo fmt
cargo run -- --help         # CLI usage
cargo run -- --probe        # inspect the V4L2 device and exit
cargo run -- --list-decoders # only works with --features gstreamer
```

`Cargo.lock` is committed and dependencies are pinned with `=`, so avoid
regenerating the lockfile casually.

From `android/` (rawdrawandroid NativeActivity POC):

```bash
make NDK="$ANDROID_HOME/ndk/30.0.16248370"            # targetSdk 36, arm64-v8a
make clean && make ANDROIDTARGET=37 NDK=...           # targetSdk 37 variant
adb install -r androidcam.apk
adb shell am start -n org.tcsc.androidcam/android.app.NativeActivity
adb logcat -s AndroidCam:V
```

Pass `NDK=` explicitly: `$ANDROID_HOME/ndk` may contain empty stub directories, so
the Makefile's wildcard cannot be trusted to pick the real NDK. Only
`arm64-v8a` is built for the S22 Ultra.

`./build_app.sh` from the repo root wraps the build; `./build_app.sh --publish`
installs, grants camera, and launches on the connected phone.
`./build_app.sh --update-deps` fetches upstream rawdrawandroid and prints the
new commit for review; it does not silently change the pin.

`adb install -r` can reset runtime permissions. Run
`tools/device.sh grant-camera` after installing and before launching when a
test must not stop at the permission dialog.

## Non-negotiable conventions

TigerStyle is a hard engineering constraint (design doc section 10), not a
suggestion: safety first, then performance, then experience.

- Fixed limits and bounded loops/queues everywhere; no recursion; no async runtime; no allocation in the data plane; no unbounded channels.
- Functions under 70 lines, lines under 100 columns, 4-space indent, explicit control flow, assertions for invariants and argument/return checks.
- Rust: `unsafe` only in `src/ffi.rs` (the crate denies it elsewhere); `missing_docs` is denied, so document public items; no `unwrap()`/`expect()` in runtime code; prefer `Result<T, Error>`.
- The dependency budget is deliberate. Do not add crates such as `serde`, `tokio`, `clap`, or `sysinfo` without a strong, documented reason; the design doc expects each dependency to be justified (it names `docs/dependencies.md`, which does not exist yet).
- Protocol code: little-endian, field-by-field serialization, fixed maximum sizes, and never cast raw network bytes to structs.

## Testing notes

- Unit tests live inline in each module; there is no separate integration-test harness yet.
- Real end-to-end testing requires `v4l2loopback` (`sudo modprobe v4l2loopback video_nr=10 exclusive_caps=1`) plus a decoder; see design doc section 13.
- The Android sender has no code or tests to run.
