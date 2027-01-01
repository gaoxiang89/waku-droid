# Narel

> **English and 简体中文**
>
> Narel is a community fork of [egoist/waku](https://github.com/egoist/waku) by
> [EGOIST](https://github.com/egoist), licensed under the same
> [GNU GPL v3.0](LICENSE). All credit for the original Waku belongs to the
> original author — thank you for building and open-sourcing it.
>
> **Most users should use the original app instead**: download it at
> [waku.sh](https://waku.sh) or follow
> [egoist/waku](https://github.com/egoist/waku) for the canonical, signed
> macOS, Linux, and Windows builds.
>
> This fork packages Windows builds with WSL and SSH host support, and is
> shared in case it is useful. The window title, menus, and command are
> **Narel**. `narel --version` reports `community fork of egoist/waku, GPL-3.0`.
> The complete source lives in this repository.

**关于本 fork**

> Narel 是 [EGOIST](https://github.com/egoist) 的
> [egoist/waku](https://github.com/egoist/waku) 的社区 fork，遵循与原版相同的
> [GNU GPL v3.0](LICENSE)。原版 Waku 及其全部成果归原作者所有，感谢原作者的开发与开源。
>
> **一般用户请使用原版**：前往 [waku.sh](https://waku.sh) 下载，或关注
> [egoist/waku](https://github.com/egoist/waku) 获取官方签名的 macOS、Linux
> 和 Windows 版本。
>
> 本 fork 以终端为主界面，保留项目侧边栏、文件编辑、Git 和内嵌浏览器，
> 桌面端可在本地、WSL 或 SSH 主机的终端中运行命令行工具。
> [Android 客户端](mobile/android/README.md)还可在这些主机上新建 Antigravity 和 Codex 原生对话。
> 从[最新版本](https://github.com/gaoxiang89/waku-droid/releases/latest)下载
> Windows x86_64 安装包或便携版。窗口标题、菜单和命令使用 **Narel**。

Narel is a fast, native desktop workspace for terminals, files, and Git on
local, WSL, and SSH hosts. It is built in Rust with
[GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) and keeps
projects and terminals on their respective hosts. The desktop focuses on
terminals. [Narel Mobile](mobile/android/README.md) also supports structured
Antigravity and Codex conversations through the desktop gateway.

## Install

On Windows, run `Narel-<version>-x86_64-Setup.exe` from the
[latest fork release](https://github.com/gaoxiang89/waku-droid/releases/latest).
It installs per-user and updates itself. A portable `.zip` is published
alongside it. Both include Linux daemons for x86_64 and aarch64 hosts.
See [docs/windows.md](docs/windows.md) for requirements and data locations.

This fork publishes Windows desktop packages only. For local builds, follow
the [Linux instructions](docs/linux.md) or the
[macOS development setup](CONTRIBUTING.md#development-setup).

To work on a remote machine, open a WSL distribution or SSH host from
**Settings → Connections**. See [docs/remote.md](docs/remote.md).

### Command line

Open a local or remote folder in Narel directly from a terminal.

```sh
narel .                                  # open the current directory
narel /path/to/project                   # open a folder (or a file's parent folder)
narel --host ssh:build /srv/app          # open a folder on an SSH host
narel --host wsl:Ubuntu-24.04 ~/src/app  # open a folder in a WSL distribution
```

- **Windows:** the installer adds `<install-dir>\bin` (`narel.exe`) to your
  user `PATH` by default; portable zips ship it at `<dir>\bin\`
  ([docs/windows.md](docs/windows.md#command-line)).
- **Linux:** `install.sh` links `bin/narel` into `~/.local/bin`
  ([docs/linux.md](docs/linux.md#command-line)).
- **macOS:** symlink the app binary onto your `PATH`:
  `ln -sf /Applications/Narel.app/Contents/MacOS/Narel /usr/local/bin/narel`.
- **WSL & SSH hosts:** `narel .` works automatically inside Narel's built-in
  remote terminal, and a release bridge links `narel` into
  `~/.local/bin` for other shells
  ([docs/remote.md](docs/remote.md#opening-workspaces-from-the-command-line)).

## Highlights

- Terminal-first layout with tabs, splits, persistent daemon-backed terminals,
  and per-workspace terminal layouts.
- Files pane with file tree, editor, find and replace, upload/download, rename,
  create, delete, and Markdown preview.
- Git graph, commit details, working-tree diff with multiple sources, branch
  switching and creation, stage/unstage/discard, and commit/push.
- Multiple connections in one window: local, WSL distributions, and SSH hosts,
  each with its own project catalog and terminal sessions.
- Embedded browser tab and open-in app shortcuts on the local host.
- Store app and project state locally, with no Narel account or remote service
  required.

## Architecture

The native desktop is an RPC client of the standalone `narel-daemon` process.
Terminals, workspace filesystem and Git operations, and the per-host project
catalog run in [`waku-core`](crates/waku-core), behind the authenticated,
versioned WebSocket contract in [`waku-protocol`](crates/waku-protocol). Narel
Desktop depends on [`waku-client`](crates/waku-client), not on the daemon
implementation. Paths returned by the daemon always refer to the daemon host.
The desktop retains only presentation state.

Configuration ownership is separate too: the Release desktop writes
`~/.narel/app.json`, while Debug stays isolated at `temp/app.json`. Each host
stores its project catalog (`projects.json`) beside its daemon data. The
desktop's Settings → Daemon page can explicitly expose the child daemon on a
fixed port, configure exact browser origins, and copy its stable
authentication token. It remains loopback-only by default.

When connected to a daemon managed outside the desktop process, Narel never
interprets daemon paths on the client machine: files, diffs, Git, projects, and
terminals all use daemon RPC.

Release apps bundle `narel-daemon`. Development keeps the daemon at
`target/debug/narel-debug-daemon`, allowing daemon-only edits to rebuild and
replace the daemon without relaunching Narel Debug (`Narel Debug.app`).

## Development

Development is supported on macOS, Linux, and Windows and requires
[Rust](https://www.rust-lang.org/tools/install) and [Bun](https://bun.sh/).
CI uses Rust 1.97.0. Linux supports both Wayland and X11, and Windows needs
the MSVC toolchain. Install the native build prerequisites listed in
[CONTRIBUTING.md](CONTRIBUTING.md) first.

```sh
bun run dev
```

The embedded browser uses WebView2 on Windows and WKWebView on macOS.
Projects, terminals, files, diffs, Git, and file editing run on all three platforms.

See [CONTRIBUTING.md](CONTRIBUTING.md) for the development workflow and checks.
The [release workflow](.github/workflows/release.yml) builds the Windows
installer, portable archive, and signed update feed for this fork.

## Sponsorship

You can support the project development via [GitHub Sponsors](https://github.com/sponsors/egoist).
Sponsoring supports the original author, whose work this fork builds on.

## License

Narel is licensed under the [GNU General Public License v3.0 only](LICENSE).

This fork is a derivative work of [egoist/waku](https://github.com/egoist/waku)
by EGOIST, redistributed under the same GPL v3.0 license with full source code
available in this repository. Original copyright belongs to the original
author.
