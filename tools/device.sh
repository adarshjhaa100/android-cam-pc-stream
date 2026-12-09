#!/usr/bin/env bash
# Safe, allowlisted adb wrapper for the camera POC.
#
# It refuses to run unless exactly one device is connected and it is the
# expected phone, and it only exposes commands that touch our own package
# or read diagnostics. There is deliberately no arbitrary `adb shell`.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ADB="${ADB:-adb}"
PACKAGE="org.tcsc.androidcam"
ACTIVITY="$PACKAGE/android.app.NativeActivity"
APK="$ROOT/android/androidcam.apk"
EXPECTED_MODEL="${EXPECTED_MODEL:-SM-S908E}"
SERIAL=""

usage() {
	cat <<'EOF'
usage: tools/device.sh <command> [args]

commands:
  status                 list attached devices
  install                install/update android/androidcam.apk
  start                  launch the POC activity
  stop                   force-stop only our package
  logs                   follow AndroidCam logcat
  logs-dump              dump AndroidCam logcat and exit
  tap X Y                send one tap to the device
  screenshot [PATH]      save a screenshot (default /tmp/opencode/screenshot.png)
  uninstall              uninstall only our package
  grant-camera           grant CAMERA to our package
  revoke-camera          revoke CAMERA from our package (for permission testing)
EOF
}

require_device() {
	local devices
	devices="$("$ADB" devices | awk 'NR > 1 && $2 == "device" { print $1 }')"
	local count
	count="$(printf '%s\n' "$devices" | sed '/^$/d' | wc -l)"
	if [ "$count" -ne 1 ]; then
		echo "expected exactly one adb device, found $count; refusing to act" >&2
		exit 1
	fi
	SERIAL="$devices"
	local model
	model="$("$ADB" -s "$SERIAL" shell getprop ro.product.model | tr -d '\r')"
	if [ "$model" != "$EXPECTED_MODEL" ]; then
		echo "connected device is '$model', expected '$EXPECTED_MODEL'; refusing to act" >&2
		exit 1
	fi
}

command="${1:-}"
case "$command" in
status)
	"$ADB" devices -l
	;;
install)
	require_device
	"$ADB" -s "$SERIAL" install -r "$APK"
	;;
start)
	require_device
	"$ADB" -s "$SERIAL" shell am start -n "$ACTIVITY"
	;;
stop)
	require_device
	"$ADB" -s "$SERIAL" shell am force-stop "$PACKAGE"
	;;
logs)
	require_device
	"$ADB" -s "$SERIAL" logcat -s AndroidCam:V
	;;
logs-dump)
	require_device
	"$ADB" -s "$SERIAL" logcat -d -s AndroidCam:V
	;;
tap)
	require_device
	if [ "$#" -ne 3 ]; then
		usage
		exit 2
	fi
	"$ADB" -s "$SERIAL" shell input tap "$2" "$3"
	;;
screenshot)
	require_device
	output="${2:-/tmp/opencode/screenshot.png}"
	mkdir -p "$(dirname "$output")"
	"$ADB" -s "$SERIAL" exec-out screencap -p > "$output"
	echo "$output"
	;;
uninstall)
	require_device
	"$ADB" -s "$SERIAL" uninstall "$PACKAGE"
	;;
grant-camera)
	require_device
	"$ADB" -s "$SERIAL" shell pm grant "$PACKAGE" android.permission.CAMERA
	;;
revoke-camera)
	require_device
	"$ADB" -s "$SERIAL" shell pm revoke "$PACKAGE" android.permission.CAMERA
	;;
*)
	usage
	exit 2
	;;
esac
