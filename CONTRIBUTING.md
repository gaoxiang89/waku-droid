# Contributing to Narel

Thanks for helping improve Narel. Bug reports, focused fixes, tests, and
well-scoped features are welcome.

## Development setup

The debug app requires:

- macOS, Linux (Wayland or X11), or Windows 10 1809 and newer
- Rust (CI uses 1.97.0)
- Bun

On Ubuntu and Debian, install the Linux compiler and GPUI runtime
prerequisites with:

```sh
sudo apt install build-essential clang cmake pkg-config libfontconfig-dev \
  libwayland-dev libx11-xcb-dev libxi-dev libxtst-dev libxkbcommon-x11-dev libvulkan1 \
  xdg-desktop-portal
```

Equivalent packages are available on Fedora, Arch, and other desktop Linux
distributions. A working Vulkan driver is required at runtime.

Install dependencies and start the development watcher from the repository
root:

```sh
bun install
bun run dev
```

On macOS the watcher builds and signs `target/debug/Narel Debug.app`. On Linux
and Windows it builds `target/debug/narel` or `target/debug/narel.exe`.
The separate `narel-debug-daemon` owns terminals, files, and Git operations.
Daemon-only edits rebuild that process. Live terminals may delay replacement.
Desktop edits rebuild and relaunch the app. Keep the watcher running while you work. Do
not start a second watcher or manually relaunch the debug app. Press `Ctrl-C`,
or quit the app, to stop it.

The embedded browser is available on macOS and Windows.

Windows needs the MSVC toolchain (Visual Studio Build Tools with the C++
workload and the Windows SDK) so Cargo can link and so the resource compiler
is available for the executable's icon and version block.

## Linux bundle

To produce a distro-compatible release archive with the desktop and daemon
binaries, desktop entry, icon, and license:

```sh
./scripts/bundle-linux.sh
```

The archive is written under `target/release` with an install-prefix layout
(`bin/` and `share/`) beneath one versioned directory. It intentionally does
not bundle system graphics libraries; distribution packages should declare
those runtime dependencies normally.

Install the local build with the script from this checkout.

```sh
WAKU_BUNDLE_PATH=target/release/narel-<version>-<target>.tar.gz \
  sh website/public/install.sh
```

[docs/linux.md](docs/linux.md) documents both paths for users.

## Windows bundle

To produce the portable archive and the installer, on Windows:

```sh
bun scripts/bundle-windows.ts
```

Both land under `target/release`. The zip contains `narel.exe`, the console CLI
at `bin/narel.exe`, and `narel-daemon.exe` with the ConPTY sidecars in
`daemon/<version>-<architecture>/`. Set
`WAKU_REMOTE_DAEMONS_DIR` to include Linux daemons for WSL and SSH.
The installer is built from
[`resources/windows/narel.iss`](resources/windows/narel.iss), so Inno Setup 6.3
or newer must be installed (`choco install innosetup`) — the architecture
gate uses identifiers added in 6.3. Set `WINDOWS_CERTIFICATE`
(base64 `.pfx`) and `WINDOWS_CERTIFICATE_PASSWORD` to Authenticode-sign them;
without those the script packages unsigned binaries and says so.
[docs/windows.md](docs/windows.md) documents installing for users, and
the [release workflow](.github/workflows/release.yml) generates the signed update feed.

## Making changes

- Before starting work on anything larger than a bug fix, open an issue and
  discuss the proposal first.
- Keep changes focused and follow the existing Rust and GPUI conventions.
- Keep filesystem, process, network, and other blocking work off the UI thread.
  Rendering and row-building paths must read data already held in memory.
- Keep long collections virtualized and per-frame work proportional to visible
  content.
- Make every mouse control keyboard-operable, preserve visible focus, honor
  reduce-motion settings, and do not communicate state with color alone.
- Keep workspace features consistent across local, WSL, and SSH hosts.
- Add or update tests for behavior that can be verified without the UI.

## Checks

Run the focused checks relevant to your change, then run the full baseline
before opening a pull request:

```sh
cargo fmt --package waku --package waku-protocol --package waku-client --package waku-core --package waku-daemon -- --check
cargo check
cargo test --locked
cargo check --locked --package waku-client --example remote_connect
bun test scripts/packaging.test.ts
```

When a Rust wire type changes, bump `PROTOCOL_VERSION` when the change is
breaking and update both the desktop client and daemon in the same change.

For user-visible changes, wait for the watcher to report a successful rebuild
and validate the freshly relaunched app. Include screenshots or a short
recording in the pull request when they make the result easier to review.

## Pull requests

Use the [pull request template](.github/pull_request_template.md) and write
your responses in your own words.

- Explain the problem and the chosen solution.
- List the checks you ran.
- Call out known limitations or follow-up work.
- Link the related issue, if one exists.

### AI policy

- **Disclose all AI usage.** In your pull request description or issue, name
  each tool you used and explain the extent of its involvement.
- **Understand the entire change.** You are responsible for the code you
  submit and all actions taken, including those performed by AI tools. Take
  time to review and verify the work before submitting it.
- **PR descriptions and comments must not be LLM generated.** Write them
  yourself, in your own words. PRs with obviously LLM-generated descriptions
  or comments will be closed immediately without review. This is especially
  important when submitting multiple PRs in a short period. A PR may be
  reopened once the text is corrected.
- These requirements also apply to issues, though enforcement is less strict.
- There is no vouching system at this time, though one may be added in the
  future.

AI-assisted contributions are welcome. This policy aims to prevent low-effort
submissions and preserve Waku's standards for code quality, performance, and
maintainability.

## License

By contributing, you agree that your contribution will be licensed under the
[GNU General Public License v3.0 only](LICENSE).
