#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ANDROID_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${ANDROID_DIR}/../.." && pwd)"
CRATE_MANIFEST="${REPO_ROOT}/crates/waku-mobile-core/Cargo.toml"
JNI_LIBS_DIR="${ANDROID_DIR}/app/src/main/jniLibs"
KOTLIN_OUT_DIR="${ANDROID_DIR}/app/src/main/java"

mkdir -p "${JNI_LIBS_DIR}" "${KOTLIN_OUT_DIR}"

echo "==> Building Rust mobile core for Android (arm64-v8a, x86_64)..."
cargo ndk \
  --manifest-path "${CRATE_MANIFEST}" \
  -t arm64-v8a \
  -t x86_64 \
  -o "${JNI_LIBS_DIR}" \
  build --locked --release --package waku-mobile-core

echo "==> Building unstripped host cdylib for UniFFI metadata extraction..."
cargo build --locked \
  --manifest-path "${CRATE_MANIFEST}" \
  --package waku-mobile-core \
  --lib

TARGET_DIR="$(cargo metadata --manifest-path "${CRATE_MANIFEST}" --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
BINDGEN_LIB=""
for candidate in \
  "${TARGET_DIR}/debug/libwaku_mobile_core.so" \
  "${TARGET_DIR}/debug/libwaku_mobile_core.dylib" \
  "${TARGET_DIR}/debug/waku_mobile_core.dll"; do
  if [[ -f "${candidate}" ]]; then
    BINDGEN_LIB="${candidate}"
    break
  fi
done

if [[ -z "${BINDGEN_LIB}" ]]; then
  echo "Error: compiled unstripped host waku_mobile_core library not found under ${TARGET_DIR}/debug" >&2
  exit 1
fi

echo "==> Generating UniFFI Kotlin bindings from ${BINDGEN_LIB}..."
cargo run --locked \
  --manifest-path "${CRATE_MANIFEST}" \
  --package waku-mobile-core \
  --features cli \
  --bin uniffi-bindgen -- \
  generate --no-format \
  --library "${BINDGEN_LIB}" \
  --language kotlin \
  --out-dir "${KOTLIN_OUT_DIR}"

echo "==> Done. Native libraries: ${JNI_LIBS_DIR}"
echo "==> Done. Kotlin bindings:  ${KOTLIN_OUT_DIR}/uniffi/waku_mobile_core/waku_mobile_core.kt"
