#!/usr/bin/env bash
# Build the Android POC APK, and optionally publish it to the connected phone.
#
# usage:
#   ./build_app.sh                  build targetSdk 36
#   ./build_app.sh --target 37      build the Android 17 variant
#   ./build_app.sh --publish        build, install, grant camera, and launch
#   ./build_app.sh --clean --publish
#   ./build_app.sh --update-deps    fetch rawdrawandroid upstream, then build
#
# The NDK is passed explicitly because $ANDROID_HOME/ndk can contain empty
# stub directories. $NDK overrides the autodetected newest real NDK.
# rawdrawandroid is cloned into android/third_party/ when missing (see
# android/third_party/UPSTREAM.md for the pinned revisions).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ANDROID_DIR="$ROOT/android"
ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
APK="$ANDROID_DIR/androidcam.apk"
RAWDRAWANDROID_DIR="$ANDROID_DIR/third_party/rawdrawandroid"
RAWDRAWANDROID_REPO="${RAWDRAWANDROID_REPO:-https://github.com/cnlohr/rawdrawandroid.git}"
RAWDRAWANDROID_COMMIT="${RAWDRAWANDROID_COMMIT:-2220ef460442dece9bc85ec57e79b9ca103cbd8e}"
TARGET_SDK=36
PUBLISH=0
CLEAN=0
UPDATE_DEPS=0

usage() {
	cat <<'EOF'
Build the Android POC APK, and optionally publish it to the connected phone.

usage:
  ./build_app.sh                  build targetSdk 36
  ./build_app.sh --target 37      build the Android 17 variant
  ./build_app.sh --publish        build, install, grant camera, and launch
  ./build_app.sh --clean --publish
  ./build_app.sh --update-deps    fetch rawdrawandroid upstream, then build

The NDK is passed explicitly because $ANDROID_HOME/ndk can contain empty stub
directories. $NDK overrides the autodetected newest real NDK.
rawdrawandroid is cloned into android/third_party/ when missing; see
android/third_party/UPSTREAM.md for the pinned revisions.
EOF
}

while [ "$#" -gt 0 ]; do
	case "$1" in
	--target)
		[ "$#" -ge 2 ] || { echo "--target needs 36 or 37" >&2; exit 2; }
		TARGET_SDK="$2"
		shift 2
		;;
	--publish)
		PUBLISH=1
		shift
		;;
	--clean)
		CLEAN=1
		shift
		;;
	--update-deps)
		UPDATE_DEPS=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		echo "unknown argument: $1" >&2
		usage >&2
		exit 2
		;;
	esac
done

case "$TARGET_SDK" in
36 | 37) ;;
*)
	echo "target SDK must be 36 (Android 16) or 37 (Android 17)" >&2
	exit 2
	;;
esac

find_ndk() {
	if [ -n "${NDK:-}" ]; then
		printf '%s\n' "$NDK"
		return
	fi
	local candidate
	for candidate in "$ANDROID_HOME"/ndk/*; do
		if [ -d "$candidate/toolchains/llvm/prebuilt/linux-x86_64/bin" ]; then
			printf '%s\n' "$candidate"
		fi
	done | sort -V | tail -n 1
}

NDK="$(find_ndk)"
if [ -z "$NDK" ] || [ ! -d "$NDK" ]; then
	echo "no usable NDK found under $ANDROID_HOME/ndk; set NDK=..." >&2
	exit 1
fi
export NDK ANDROID_HOME

bootstrap_rawdrawandroid() {
	if [ -f "$RAWDRAWANDROID_DIR/Makefile" ] \
		&& [ -f "$RAWDRAWANDROID_DIR/android_native_app_glue.c" ] \
		&& [ -f "$RAWDRAWANDROID_DIR/rawdraw/CNFG.h" ]; then
		return
	fi
	if [ -e "$RAWDRAWANDROID_DIR" ]; then
		echo "$RAWDRAWANDROID_DIR exists but is incomplete; remove it and rerun" >&2
		exit 1
	fi
	command -v git >/dev/null || { echo "git is required to fetch rawdrawandroid" >&2; exit 1; }
	mkdir -p "$(dirname "$RAWDRAWANDROID_DIR")"
	git clone "$RAWDRAWANDROID_REPO" "$RAWDRAWANDROID_DIR"
	git -C "$RAWDRAWANDROID_DIR" checkout --quiet "$RAWDRAWANDROID_COMMIT"
	git -C "$RAWDRAWANDROID_DIR" submodule update --init --recursive
}

update_rawdrawandroid() {
	if [ ! -d "$RAWDRAWANDROID_DIR/.git" ]; then
		echo "$RAWDRAWANDROID_DIR is not a git clone; remove it and rerun" >&2
		exit 1
	fi
	local branch
	branch="$(git -C "$RAWDRAWANDROID_DIR" symbolic-ref --short refs/remotes/origin/HEAD 2>/dev/null || true)"
	branch="${branch#origin/}"
	if [ -z "$branch" ]; then
		branch=master
	fi
	git -C "$RAWDRAWANDROID_DIR" fetch origin "$branch"
	git -C "$RAWDRAWANDROID_DIR" checkout --quiet "$branch"
	git -C "$RAWDRAWANDROID_DIR" pull --ff-only origin "$branch"
	git -C "$RAWDRAWANDROID_DIR" submodule update --init --recursive
	local commit
	local rawdraw_commit
	commit="$(git -C "$RAWDRAWANDROID_DIR" rev-parse HEAD)"
	rawdraw_commit="$(git -C "$RAWDRAWANDROID_DIR/rawdraw" rev-parse HEAD)"
	echo "rawdrawandroid updated to $commit"
	echo "rawdraw updated to $rawdraw_commit"
	echo "To keep this, set RAWDRAWANDROID_COMMIT=$commit in build_app.sh"
	echo "and update android/third_party/UPSTREAM.md."
}

bootstrap_rawdrawandroid
if [ "$UPDATE_DEPS" -eq 1 ]; then
	update_rawdrawandroid
fi

cd "$ANDROID_DIR"
ANDROID_HOME="$ANDROID_HOME" NDK="$NDK" ./generate_compile_commands.py >/dev/null

if [ "$CLEAN" -eq 1 ]; then
	make clean NDK="$NDK"
fi
make "ANDROIDTARGET=$TARGET_SDK" NDK="$NDK"

if [ ! -f "$APK" ]; then
	echo "build finished but $APK is missing" >&2
	exit 1
fi
echo "built $APK (targetSdk $TARGET_SDK, NDK $(basename "$NDK"))"

if [ "$PUBLISH" -eq 1 ]; then
	"$ROOT/tools/device.sh" install
	# adb install -r may reset runtime permissions.
	"$ROOT/tools/device.sh" grant-camera
	"$ROOT/tools/device.sh" stop || true
	"$ROOT/tools/device.sh" start
fi
