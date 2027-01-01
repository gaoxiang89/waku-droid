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
  build --release --package waku-mobile-core

echo "==> Generating UniFFI Kotlin bindings..."
BINDGEN_LIB=""
for candidate in \
  "${JNI_LIBS_DIR}/arm64-v8a/libwaku_mobile_core.so" \
  "${JNI_LIBS_DIR}/x86_64/libwaku_mobile_core.so"; do
  if [[ -f "${candidate}" ]]; then
    BINDGEN_LIB="${candidate}"
    break
  fi
done

if [[ -z "${BINDGEN_LIB}" ]]; then
  TARGET_DIR="$(cargo metadata --manifest-path "${CRATE_MANIFEST}" --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
  for ext in so dylib dll; do
    prefix="lib"
    [[ "${ext}" == "dll" ]] && prefix=""
    if [[ -f "${TARGET_DIR}/release/${prefix}waku_mobile_core.${ext}" ]]; then
      BINDGEN_LIB="${TARGET_DIR}/release/${prefix}waku_mobile_core.${ext}"
      break
    fi
  done
fi

if [[ -z "${BINDGEN_LIB}" ]]; then
  echo "Error: compiled waku_mobile_core library not found" >&2
  exit 1
fi

cargo run \
  --manifest-path "${CRATE_MANIFEST}" \
  --package waku-mobile-core \
  --features cli \
  --bin uniffi-bindgen -- \
  generate \
  --library "${BINDGEN_LIB}" \
  --language kotlin \
  --out-dir "${KOTLIN_OUT_DIR}"

echo "==> Done. Native libraries: ${JNI_LIBS_DIR}"
echo "==> Done. Kotlin bindings:  ${KOTLIN_OUT_DIR}/uniffi/waku_mobile_core/waku_mobile_core.kt"
