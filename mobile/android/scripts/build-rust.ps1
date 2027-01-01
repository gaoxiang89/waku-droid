$ErrorActionPreference = "Stop"

function Invoke-Cargo {
    & cargo @args
    if ($LASTEXITCODE -ne 0) { throw "cargo failed (exit code $LASTEXITCODE)" }
}

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$AndroidDir = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent (Split-Path -Parent $AndroidDir)
$CrateManifest = Join-Path $RepoRoot "crates\waku-mobile-core\Cargo.toml"
$JniLibsDir = Join-Path $AndroidDir "app\src\main\jniLibs"
$KotlinOutDir = Join-Path $AndroidDir "app\src\main\java"

New-Item -ItemType Directory -Force -Path $JniLibsDir, $KotlinOutDir | Out-Null

Write-Host "==> Building Rust mobile core for Android (arm64-v8a, x86_64)..."
Invoke-Cargo ndk `
    --manifest-path $CrateManifest `
    -t arm64-v8a `
    -t x86_64 `
    -o $JniLibsDir `
    build --locked --release --package waku-mobile-core

Write-Host "==> Building unstripped host cdylib for UniFFI metadata extraction..."
Invoke-Cargo build --locked `
    --manifest-path $CrateManifest `
    --package waku-mobile-core `
    --lib

$Metadata = Invoke-Cargo metadata --manifest-path $CrateManifest --no-deps --format-version 1 | ConvertFrom-Json
$TargetDir = $Metadata.target_directory
$LibraryPath = Join-Path $TargetDir "debug\waku_mobile_core.dll"
if (-not (Test-Path $LibraryPath)) {
    throw "Compiled unstripped host library not found at $LibraryPath"
}

Write-Host "==> Generating UniFFI Kotlin bindings from $LibraryPath..."
Invoke-Cargo run --locked `
    --manifest-path $CrateManifest `
    --package waku-mobile-core `
    --features cli `
    --bin uniffi-bindgen -- `
    generate --no-format `
    --library $LibraryPath `
    --language kotlin `
    --out-dir $KotlinOutDir

Write-Host "==> Done. Native libraries: $JniLibsDir"
Write-Host "==> Done. Kotlin bindings:  $(Join-Path $KotlinOutDir 'uniffi\waku_mobile_core\waku_mobile_core.kt')"
