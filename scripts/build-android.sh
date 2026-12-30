#!/usr/bin/env bash
# Build apkm for aarch64 Android (Termux) using the Android NDK.
#
# NDK lookup order:
#   1. $ANDROID_NDK_HOME
#   2. $HOME/Android/Sdk/ndk/r29
#   3. $HOME/Android/Sdk/ndk/r28c
#   4. $HOME/Android/Sdk/ndk/29.* (any r29 install)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

TARGET="aarch64-linux-android"
API_LEVEL="${ANDROID_API_LEVEL:-24}"
HOST_TAG="${NDK_HOST_TAG:-linux-x86_64}"

find_ndk() {
  if [ -n "${ANDROID_NDK_HOME:-}" ] && [ -d "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$HOST_TAG" ]; then
    echo "$ANDROID_NDK_HOME"
    return 0
  fi
  local cand
  for cand in \
    "$HOME/Android/Sdk/ndk/r29" \
    "$HOME/Android/Sdk/ndk/r28c" \
    "$HOME"/Android/Sdk/ndk/29.*; do
    if [ -d "$cand/toolchains/llvm/prebuilt/$HOST_TAG" ]; then
      echo "$cand"
      return 0
    fi
  done
  return 1
}

if ! NDK="$(find_ndk)"; then
  echo "error: Android NDK not found." >&2
  echo "  Download https://dl.google.com/android/repository/android-ndk-r29-linux.zip" >&2
  echo "  and unpack it to \$HOME/Android/Sdk/ndk/r29 (or set ANDROID_NDK_HOME)." >&2
  exit 1
fi

TOOLCHAIN="$NDK/toolchains/llvm/prebuilt/$HOST_TAG/bin"
CC="$TOOLCHAIN/${TARGET}${API_LEVEL}-clang"
CXX="$TOOLCHAIN/${TARGET}${API_LEVEL}-clang++"
AR="$TOOLCHAIN/llvm-ar"
RANLIB="$TOOLCHAIN/llvm-ranlib"

if [ ! -x "$CC" ]; then
  echo "error: NDK compiler not found or not executable: $CC" >&2
  exit 1
fi

if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
    echo "==> installing Rust target $TARGET"
    rustup target add "$TARGET"
  fi
fi

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC"
export CC_aarch64_linux_android="$CC"
export CXX_aarch64_linux_android="$CXX"
export AR_aarch64_linux_android="$AR"
export RANLIB_aarch64_linux_android="$RANLIB"

# Strip local build paths from the binary (keep any user-provided RUSTFLAGS).
REMAP_FLAGS="--remap-path-prefix=$PWD=/apkm --remap-path-prefix=${HOME:-/root}=/build"
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$REMAP_FLAGS"

echo "==> NDK: $NDK"
echo "==> CC:  $CC"
# The script adds --locked itself; do not pass --locked as an argument.
cargo build --target "$TARGET" --release --locked "$@"
echo "built: target/$TARGET/release/apkm"
