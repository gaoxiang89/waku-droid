# Narel Mobile (Android)

Focused Android native client for remote CLI conversations (Claude Code, Codex, OpenCode, Shell) hosted on your desktop Narel gateway (`crates/waku-gateway`) across Local, WSL, and SSH hosts.

> **Product Scope:** Strictly CLI conversations, viewing, chat-style & direct PTY input, screenshot/image staging, and host/gateway connection management. No file tree, code editor, or Git panels.

## Architecture

- **Shared Rust Core (`crates/waku-mobile-core`)**: WebSocket transport, strict HTTPS/WSS enforcement, exponential backoff reconnect, `ConnectivityManager` fast reconnect, terminal stream `offset` resume/deduplication, binary output frame decoding, and weak-network-safe write semantics. Exposed to Kotlin via UniFFI (`uniffi.waku_mobile_core`).
- **Native Android UI (`mobile/android/app`)**: Kotlin + Jetpack Compose (Material 3) + Termux `terminal-view` (`0.118.1`) + CameraX + ZXing + Android Keystore AES-256-GCM + `BiometricPrompt` + optional `GatewayMonitorService` foreground notification monitor.

## Screens

1. **CLI Conversations (`SessionsScreen`)**: Connection status bar, host filter pills (`All`, `Local`, `WSL`, `SSH`), pinned **Needs Attention** cards, flat `Host -> Project` session cards (`Tab 1 · 1/2` badges, status dots, last output preview, exit code chip), and `+` FAB to open a new CLI terminal in a registered project.
2. **CLI Terminal (`TerminalScreen`)**: Sibling-pane switcher pills, three display modes (**Follow Desktop**, **Mobile Fit**, **Text Reader**), Termux `TerminalView` canvas with non-blocking reconnect banner, default **Native Chat Composer** (CJK IME / voice input, bracketed paste submit, image attachment upload, quick-action pills) with 1-tap toggle to **Direct PTY Keyboard Mode** + Extra Keys bar, and Read-Only device enforcement.
3. **Connections & Settings (`SettingsScreen`)**: Multi-PC gateway switcher, QR / manual pairing (`narel-pair://v1`), saved/connected host status with remote Reconnect, font size, theme, keep-screen-on, biometric unlock, background monitor service toggle, and custom quick-action macros.

## Prerequisites

- Rust toolchain with Android targets:
  ```bash
  rustup target add aarch64-linux-android x86_64-linux-android
  cargo install cargo-ndk
  ```
- Android NDK (`ANDROID_NDK_HOME` configured)
- JDK 17+ and Android SDK (API 35)
- Gradle 8.10+ (or Android Studio)

## Build Steps

1. Build the Rust native libraries (`libwaku_mobile_core.so`) and regenerate Kotlin UniFFI bindings:
   - Linux/macOS:
     ```bash
     ./scripts/build-rust.sh
     ```
   - Windows PowerShell:
     ```powershell
     .\scripts\build-rust.ps1
     ```
2. Build the Android APK:
   ```bash
   gradle assembleDebug
   # or release:
   gradle assembleRelease
   ```

## GitHub Actions CI (`Android APK`)

`.github/workflows/android.yml` builds the Android APK automatically on `main` pushes and PRs touching `mobile/android/**`, `crates/waku-mobile-core/**`, or `crates/waku-gateway-protocol/**`, and supports manual `workflow_dispatch` (`build_type`: `debug` or `release`).

- **Debug builds** require no secrets and upload `narel-mobile-android-debug` (`*.apk`).
- **Signed Release builds** (optional) use these repository secrets when `build_type=release`:
  - `ANDROID_KEYSTORE_BASE64`: Base64-encoded JKS/PKCS12 keystore file
  - `ANDROID_KEYSTORE_PASSWORD`: Keystore password
  - `ANDROID_KEY_ALIAS`: Signing key alias
  - `ANDROID_KEY_PASSWORD`: Signing key password
  - If any of these secrets are unset on a `release` dispatch, CI builds an unsigned release APK and uploads it as `narel-mobile-android-release`.

Local signed release builds can set `ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, and `ANDROID_KEY_PASSWORD` in the environment before running `gradle assembleRelease`.

## Security Notes

- `res/xml/network_security_config.xml` enforces `cleartextTrafficPermitted="false"`.
- Paired gateway tokens are encrypted at rest with an Android Keystore AES-256-GCM key (`GatewayStorage.kt`).
- `android:allowBackup="false"` prevents credentials from leaving the device via cloud/ADB backup.
- No remote SSH keys, passwords, or private host addresses are ever stored on the phone.
