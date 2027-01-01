$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$AndroidDir = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent (Split-Path -Parent $AndroidDir)
$CrateManifest = Join-Path $RepoRoot "crates\waku-mobile-core\Cargo.toml"
$JniLibsDir = Join-Path $AndroidDir "app\src\main\jniLibs"
$KotlinOutDir = Join-Path $AndroidDir "app\src\main\java"

New-Item -ItemType Directory -Force -Path $JniLibsDir, $KotlinOutDir | Out-Null

Write-Host "==> Building Rust mobile core for Android (arm64-v8a, x86_64)..."
cargo ndk `
    --manifest-path $CrateManifest `
    -t arm64-v8a `
    -t x86_64 `
    -o $JniLibsDir `
    build --release

$LibraryPath = Join-Path $JniLibsDir "arm64-v8a\libwaku_mobile_core.so"
if (-not (Test-Path $LibraryPath)) {
    $LibraryPath = Join-Path $JniLibsDir "x86_64\libwaku_mobile_core.so"
}
if (-not (Test-Path $LibraryPath)) {
    throw "Compiled libwaku_mobile_core.so not found in $JniLibsDir"
}

Write-Host "==> Generating UniFFI Kotlin bindings..."
cargo run `
    --manifest-path $CrateManifest `
    --features cli `
    --bin uniffi-bindgen -- `
    generate `
    --library $LibraryPath `
    --language kotlin `
    --out-dir $KotlinOutDir

Write-Host "==> Done. Native libraries: $JniLibsDir"
Write-Host "==> Done. Kotlin bindings:  $(Join-Path $KotlinOutDir 'uniffi\waku_mobile_core\waku_mobile_core.kt')"
