# Narel Mobile (Android)

Focused Android native client for remote CLI conversations (Claude Code, Codex, OpenCode, Shell) hosted on your desktop Narel gateway (`crates/waku-gateway`) across Local, WSL, and SSH hosts.

> **Product Scope:** Strictly CLI conversations, viewing, chat-style & direct PTY input, screenshot/image staging, and host/gateway connection management. No file tree, code editor, or Git panels.

## Architecture

- **Shared Rust Core (`crates/waku-mobile-core`)**: WebSocket transport, strict HTTPS/WSS enforcement, exponential backoff reconnect, `ConnectivityManager` fast reconnect, terminal stream `offset` resume/deduplication, binary output frame decoding, and weak-network-safe write semantics. Exposed to Kotlin via UniFFI (`uniffi.waku_mobile_core`).
- **Native Android UI (`mobile/android/app`)**: Kotlin + Jetpack Compose (Material 3), Termux `TerminalRenderer` and `TerminalEmulator` (0.118.1), CameraX + ZXing, Android Keystore AES-256-GCM, `BiometricPrompt` and an optional foreground notification monitor.

## Screens

1. **CLI Conversations (`SessionsScreen`)**: Connection status bar, host filter pills (`All`, `Local`, `WSL`, `SSH`), pinned **Needs Attention** cards, flat `Host -> Project` session cards (`Tab 1 · 1/2` badges, status dots, last output preview, exit code chip), and `+` FAB to open a new CLI terminal in a registered project.
2. **CLI Terminal (`TerminalScreen`)**: Tap the title to switch sessions or swipe it to move between sibling panes. Use the native composer for CJK input, voice input and attachments, or switch to the direct PTY keyboard. Swipe up on a marked key or press Shift+Enter while it has focus to send its alternate action.
3. **Connections & Settings (`SettingsScreen`)**: Multi-PC gateway switcher, QR / manual pairing (`narel-pair://v1`), saved/connected host status with remote Reconnect, font size, theme, keep-screen-on, biometric unlock, background monitor service toggle, and custom quick-action macros.

### Terminal display modes

- **Mobile Fit (适配)** adjusts the remote grid after the keyboard, font size or window changes settle. A writable, running session starts in this mode if the gateway reports no size controller. Automatic fitting yields to the desktop. Choosing Fit explicitly can take over sizing unless a remote desktop has locked it.
- **Follow Desktop (桌面)** keeps the desktop grid. Narrow panes use larger text and wide panes follow the cursor. Pan to inspect another part of the terminal, then tap **回到光标** to resume following.
- **Text Reader (文本)** shows a selectable transcript with copy actions.

The host daemon handles terminal device and color queries. Android renders the stream and suppresses Termux's automatic replies during both replay and live output. User mouse reports still travel through the terminal input queue.

## Prerequisites

- Rust toolchain with Android targets:
  ```bash
  rustup target add aarch64-linux-android x86_64-linux-android
  cargo install cargo-ndk
  ```
- JDK 17 (`JAVA_HOME`) and Android SDK (`ANDROID_HOME`) with platform-tools, platform 35, build-tools 35.0.0 and NDK 27.2.12479018 (`ANDROID_NDK_HOME`).
- The included wrapper downloads and verifies Gradle 8.11.1. No global Gradle install is required.

## Build Steps

From `mobile/android`:

1. Build both native libraries (`arm64-v8a` and `x86_64`) and regenerate Kotlin UniFFI bindings. Repeat after Rust API or `crates/waku-mobile-core/uniffi.toml` changes. The generator uses the unstripped host library and API 26-compatible cleanup. Commit the generated file as-is, not `jniLibs` binaries.
   - Linux/macOS:
     ```bash
     bash ./scripts/build-rust.sh
     ```
   - Windows PowerShell:
     ```powershell
     .\scripts\build-rust.ps1
     ```
2. Test and build (use `.\gradlew.bat` on Windows):
   ```bash
   ./gradlew testDebugUnitTest lintDebug assembleDebug
   # or release:
   ./gradlew assembleRelease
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

Local signed release builds can set `ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, and `ANDROID_KEY_PASSWORD` in the environment before running `./gradlew assembleRelease`.

## Gateway configuration and security

- Apply the public **HTTPS** URL on the desktop before opening the pairing window. Verify the displayed host and path on the phone before confirming. The desktop listener is plain HTTP on loopback; use a TLS reverse proxy or tunnel, including for local development. `adb reverse` by itself does not provide TLS.
- Pairing and WebSocket connections use the same rustls policy, initialized from Android's default trust manager. The app trusts system CAs, not arbitrary user-installed certificates. Hostname validation is always required. Pairing does not follow redirects.
- For a private deployment place `gateway-ca-host.txt` (one exact host without scheme, path or port) and `gateway-ca.der` (its DER-encoded public CA certificate, never a private key) in `app/src/main/assets/` or `app/src/debug/assets/` before building. Only that CA is trusted for that host; other hosts retain system roots. Both files are local build inputs, ignored by Git. An incomplete pair is an error.
- Biometric lock gates initial credential loading and requires authentication after the activity stops. It does not require a new Keystore prompt per operation: the optional monitor can continue with an existing connection. Notifications hide sensitive content on the lock screen. Android 15+ limits background `dataSync` time; a timeout disables the monitor until it is enabled again.

- `res/xml/network_security_config.xml` enforces `cleartextTrafficPermitted="false"`.
- Paired gateway tokens are encrypted at rest with an Android Keystore AES-256-GCM key (`GatewayStorage.kt`).
- `android:allowBackup="false"` prevents credentials from leaving the device via cloud/ADB backup.
- No remote SSH keys, passwords, or private host addresses are ever stored on the phone.
