# Narel Mobile (Android)

Android client for Antigravity and Codex conversations and remote terminals
on Local, WSL and SSH hosts through the Narel desktop gateway.

## Agent conversations

Use a desktop and host daemon built from this revision (daemon protocol 20).
Pair a device with full access to the desired hosts. Install and sign in to
`agy` or `codex` on the host where the project is registered. When the gateway
advertises `agent_chat_v1`, the home screen opens on conversations. The
terminal button opens the existing terminal list, where **＋** opens a shell.
Older gateways and read-only devices retain their terminal view.

On the conversation list, tap **＋** and choose the host, project and agent.
The branch label shows the current checkout. Sending the first prompt launches
`agy acp` or `codex app-server` over stdio on that host. The model menu uses
the host's last advertised models and also accepts an explicit model ID.
Use the conversation menu to adjust model and permissions between turns.
The Antigravity choices are default and plan mode. The Codex choices are
workspace-write and read-only with on-request approvals. The phone can
answer permission requests, stop the current turn, copy code and expand
groups of consecutive tool calls. Images use native provider input blocks.
Other attachments are referenced by their staged host path.

Each active turn runs independently of the phone connection. The foreground
conversation fetches changed rows by revision while work is in progress.
Reconnects refresh that view without sending the prompt again. The daemon
stores transcripts and provider session IDs in `mobile-chats.sqlite3` next
to its project catalog, scoped to the paired device. Later turns resume
the provider session. Removing a conversation deletes the mobile history
on that host and leaves provider history and files intact. Existing PTYs
remain accessible independently. They are not imported into agent history.

## Architecture

- **Shared Rust Core (`crates/waku-mobile-core`)**: WebSocket transport, strict HTTPS/WSS enforcement, exponential backoff reconnect, `ConnectivityManager` fast reconnect, terminal stream `offset` resume/deduplication, binary output frame decoding, and weak-network-safe write semantics. Exposed to Kotlin via UniFFI (`uniffi.waku_mobile_core`).
- **Native Android UI (`mobile/android/app`)**: Kotlin + Jetpack Compose (Material 3), Termux `TerminalRenderer` and `TerminalEmulator` (0.118.1), CameraX + ZXing, Android Keystore AES-256-GCM, `BiometricPrompt` and an optional foreground notification monitor.

## Screens

1. **Conversations (`SessionsScreen`, `ChatList`, `ChatScreen`)**: Host filters, running and attention indicators, and structured chat. The terminal list keeps desktop pane badges, output previews and terminal attention cards.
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

- **Debug updates** from a manual `debug` dispatch on `main` require the same
  signing secrets as Release. They retain `com.waku.mobile` and remain debuggable.
  Pull requests and unconfigured developer builds use `com.waku.mobile.debug`
  with a test key, so they install separately. No release keys are passed to PRs.
- **Signed builds** use these repository secrets:
  - `ANDROID_KEYSTORE_BASE64`: Base64-encoded JKS/PKCS12 keystore file
  - `ANDROID_KEYSTORE_PASSWORD`: Keystore password
  - `ANDROID_KEY_ALIAS`: Signing key alias
  - `ANDROID_KEY_PASSWORD`: Signing key password
  - If any of these secrets are unset on a `release` dispatch, CI builds an unsigned release APK and uploads it as `narel-mobile-android-release`.

For local Debug and Release builds, set `ANDROID_KEYSTORE_PATH`,
`ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, and `ANDROID_KEY_PASSWORD`
together. Without these variables outside CI, Gradle also recognizes the
existing `~/.waku-keys/waku-mobile-release.keystore` and reads the
`Key Alias` and `Store/Key Password` fields from `~/.waku-keys/keystore-info.txt`.
An incomplete configuration fails the build. Keep both files outside the
repository and distribute only APKs. An older Debug build signed with a
different certificate under `com.waku.mobile` requires a one-time uninstall
and re-pairing. A matching signature does not enable version downgrades.

## Gateway configuration and security

- Apply the public **HTTPS** URL on the desktop before opening the pairing window. Verify the displayed host and path on the phone before confirming. The desktop listener is plain HTTP on loopback; use a TLS reverse proxy or tunnel, including for local development. `adb reverse` by itself does not provide TLS.
- Pairing and WebSocket connections use the same rustls policy, initialized from Android's default trust manager. The app trusts system CAs, not arbitrary user-installed certificates. Hostname validation is always required. Pairing does not follow redirects.
- For a private deployment place `gateway-ca-host.txt` (one exact host without scheme, path or port) and `gateway-ca.der` (its DER-encoded public CA certificate, never a private key) in `app/src/main/assets/` or `app/src/debug/assets/` before building. Only that CA is trusted for that host; other hosts retain system roots. Both files are local build inputs, ignored by Git. An incomplete pair is an error.
- Biometric lock gates initial credential loading and requires authentication after the activity stops. It does not require a new Keystore prompt per operation: the optional monitor can continue with an existing connection. Notifications hide sensitive content on the lock screen. Android 15+ limits background `dataSync` time; a timeout disables the monitor until it is enabled again.

- `res/xml/network_security_config.xml` enforces `cleartextTrafficPermitted="false"`.
- Paired gateway tokens are encrypted at rest with an Android Keystore AES-256-GCM key (`GatewayStorage.kt`).
- `android:allowBackup="false"` prevents credentials from leaving the device via cloud/ADB backup.
- No remote SSH keys, passwords, or private host addresses are ever stored on the phone.
