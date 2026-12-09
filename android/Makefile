# Android sender POC: rawdrawandroid NativeActivity + Camera2 NDK.

.DEFAULT_GOAL := all

APPNAME ?= androidcam
# No spaces: the upstream manifest rule passes this unquoted to the shell.
LABEL ?= AndroidCamPOC
PACKAGENAME ?= org.tcsc.$(APPNAME)

RAWDRAWANDROID := third_party/rawdrawandroid
SRC := main.c camera_poc.c app_permission.c

# API 36 = Android 16. Build the Android 17 variant with ANDROIDTARGET=37.
ANDROIDVERSION := 36
ANDROIDTARGET ?= 36

# Only arm64-v8a: the S22 Ultra is arm64 and this keeps the POC loop short.
TARGETS := makecapk/lib/arm64-v8a/lib$(APPNAME).so

CFLAGS := -I. -ffunction-sections -fdata-sections -Os -fvisibility=hidden -Wall -Wextra
CFLAGS += -fstack-protector-strong -D_FORTIFY_SOURCE=2
CFLAGS += -Werror=implicit-function-declaration -Werror=incompatible-pointer-types
CFLAGS += -Werror=int-conversion -Werror=return-type
LDFLAGS := -Wl,--gc-sections -Wl,-z,max-page-size=16384
LDFLAGS += -lcamera2ndk -lmediandk

# Without this, make tries to remake the included makefile through its
# built-in suffix rules and fails on the directory name.
$(RAWDRAWANDROID)/Makefile: ;
include $(RAWDRAWANDROID)/Makefile
