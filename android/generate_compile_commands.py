#!/usr/bin/env python3
"""Generate compile_commands.json for the Android C POC.

clangd (used by Zed for C) needs the NDK target and include paths to resolve
<android/log.h>, <camera/...>, and the rawdraw headers. The NDK compiler is a
cross driver, so clangd must also be started with --query-driver pointing at
it; see the Zed settings note in AGENTS.md.

Usage: python3 generate_compile_commands.py [api_level]
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path

SOURCES = [
    "main.c",
    "camera_poc.c",
    "app_permission.c",
    "third_party/rawdrawandroid/android_native_app_glue.c",
]
HOST_TAG = "linux-x86_64"


def android_home() -> Path:
    value = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not value:
        raise SystemExit("set ANDROID_HOME or ANDROID_SDK_ROOT")
    return Path(value).expanduser()


def find_ndk(home: Path) -> Path:
    override = os.environ.get("NDK")
    if override:
        return Path(override).expanduser()
    candidates = [
        path
        for path in (home / "ndk").iterdir()
        if (path / "toolchains" / "llvm" / "prebuilt" / HOST_TAG / "bin").is_dir()
    ]
    if not candidates:
        raise SystemExit(f"no usable NDK under {home / 'ndk'}")
    return max(candidates, key=lambda path: path.name)


def main() -> int:
    api = int(sys.argv[1]) if len(sys.argv) > 1 else 36
    android_dir = Path(__file__).resolve().parent
    ndk = find_ndk(android_home())
    compiler = (
        ndk
        / "toolchains/llvm/prebuilt"
        / HOST_TAG
        / "bin"
        / f"aarch64-linux-android{api}-clang"
    )
    if not compiler.is_file():
        raise SystemExit(f"compiler not found: {compiler}")

    common = [
        str(compiler),
        "-std=gnu17",
        "-DANDROID",
        f"-DANDROIDVERSION={api}",
        "-I.",
        "-Ithird_party/rawdrawandroid",
        "-Ithird_party/rawdrawandroid/rawdraw",
        "-fPIC",
        "-Os",
        "-Wall",
        "-Wextra",
    ]
    entries = [
        {
            "directory": str(android_dir),
            "file": str(android_dir / source),
            "arguments": [*common, "-c", source],
        }
        for source in SOURCES
    ]
    output = android_dir / "compile_commands.json"
    output.write_text(json.dumps(entries, indent=2) + "\n", encoding="utf-8")
    print(output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
