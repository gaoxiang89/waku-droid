# Remote hosts: WSL and SSH

Narel can run its daemon inside a WSL distribution or on an SSH host.
Terminals, file operations, and Git run where the code lives. The desktop
displays the workspace without syncing a local copy of the project.

## How it works

```
desktop                                   WSL distribution / SSH host
DaemonClient ─TCP─▶ loopback relay
                    └─ stdio ⇄ wsl.exe --exec … / ssh -T host …
                                            └─▶ narel-daemon bridge
                                                  ├─ starts or reuses the host's daemon
                                                  ├─ prints BridgeReady{token, …}
                                                  └─ relays bytes ⇄ 127.0.0.1:<daemon port>
```

- **Same daemon everywhere.** Local and remote installations of `narel-daemon`
  use the same WebSocket protocol.
- **Transport is the user's own `wsl.exe` or `ssh`.** `~/.ssh/config`,
  ssh-agent, `ProxyJump`, and known hosts apply as in a terminal. No port is
  opened on the remote host's network; the daemon binds its loopback only.
  On Windows hosts, `pwsh` and `powershell` default shells run the encoded
  payload in-process so redirected `stdin` stays with the script, while
  `cmd.exe`, Git Bash, MSYS, and Cygwin default shells invoke
  `powershell.exe -EncodedCommand` (resolving `%SystemRoot%` when `PATH` omits
  it).
- **The remote daemon outlives the connection.** `narel-daemon bridge` starts
  the daemon in its own session (`setsid`) on Unix and records its address and
  token in `~/.cache/narel/server/daemon.json` (mode `0600`, or an owner-only
  DACL on Windows). If the network drops, the desktop starts a new bridge
  and reattaches [persistent terminals](persistent-terminals.md). On Windows
  the daemon asks to break away from the SSH session's job object with
  `CREATE_BREAKAWAY_FROM_JOB`. If the host's job object does not allow
  breakaway, it falls back to a process inside that job, so closing the SSH
  session can also stop the daemon and its terminals. Use a long-lived SSH
  connection or verify breakaway on your OpenSSH host if reconnect survival
  matters.
- **Idle exit.** A bridge-managed daemon can exit after 30 minutes with no
  clients. Active child processes can delay exit for up to two hours from
  the last disconnect.
- **Upgrades.** Bridges serialize on `daemon.lock`. An older compatible
  daemon can stay running while it owns active terminals. For incompatible
  versions, Narel asks for confirmation before ending the old daemon and its
  sessions. Save your work first.

## Deployment

On connect the desktop:

1. probes the host with `uname -s; uname -m` on POSIX, then falls back to a
   PowerShell probe on Windows (Linux, macOS, or Windows; x86_64 or aarch64);
2. compares `~/.cache/narel/server/narel-daemon --fingerprint` (or
   `%USERPROFILE%\.cache\narel\server\narel-daemon.exe --fingerprint` on
   Windows) with the daemon it carries for that target, and reuses the
   install when they match;
3. otherwise copies (WSL, via `wslpath`) or streams over ssh's stdin (SSH)
   the binary into a temporary file, verifies its fingerprint, and moves it
   into place atomically. On Windows the running `.exe` is renamed aside
   before the verified temporary binary is moved in;
4. launches `narel-daemon bridge`. A reused install that reports another
   protocol version is reinstalled once.

Development builds use `~/.cache/narel-dev/server` (or
`%USERPROFILE%\.cache\narel-dev\server` on Windows) so they never replace a
released app's daemon.

The fingerprint is a 64-bit FNV-1a hash of the binary's bytes. It decides
reuse only; integrity in transit is the transport's job.

### Where the remote daemon binary comes from

For a target such as Linux x86_64 the desktop looks, in order, for:

1. `WAKU_REMOTE_DAEMON_LINUX_X86_64` (likewise `_LINUX_AARCH64`,
   `_DARWIN_AARCH64`, `_DARWIN_X86_64`, `_WINDOWS_X86_64`, and
   `_WINDOWS_AARCH64`);
2. `narel-daemon-linux-x86_64` (or
   `narel-daemon-windows-x86_64.exe`) in the package's `remote/` directory:
   next to `narel.exe` on Windows, `Contents/Resources/remote/` on macOS, and
   `share/narel/remote/` in the Linux archive;
3. in development, `target/remote-dev/`, then
   `target/<triple>/{debug,release}/narel-daemon` for the musl, gnu, and
   Windows triples;
4. the app's own `narel-daemon` when the host has the same platform.

Release CI builds statically linked `*-unknown-linux-musl` daemons for
x86_64 and aarch64 (the `remote-daemon` job), so they never depend on the
host's glibc, and the Windows x64 package carries both next to `narel.exe`.
It also carries the package's own `narel-daemon.exe`, which serves a Windows
x64 host. The current release workflow does not build a Windows ARM64
daemon, and packages for other desktop platforms do not carry a Windows
daemon; for those targets, supply one with the environment variable above
or place it in `remote/`. The bundle scripts stage remote daemons from
`WAKU_REMOTE_DAEMONS_DIR`. Local builds warn about missing architectures.
Release CI requires both Linux daemons.

## Using it

**Settings → Connections** lists WSL distributions (Windows only) and saved
SSH hosts. *Connect* installs the daemon on first use and adds that host to
the current window. Saved connections reconnect in the background at launch;
this computer's daemon remains available even if another host cannot connect.
*Test* probes, installs, and handshakes without adding the host. An SSH host
is either a `Host` alias from `~/.ssh/config` or `user@host:port`, optionally
with a private key (offered exclusively). Saving a connection does not contact it.

The sidebar groups projects by host. Click a host row to collapse or expand
its projects. Select a project to switch to its terminal workspace.

- The host row reports *Reconnecting* while its transport is down. Its last
  loaded projects remain visible and other hosts keep working.
- The host's **+** opens its own folder browser. Remote folders are listed
  by that daemon; `~` in the path field means the remote home directory.
- Git, files, and terminals use the selected project's host.
- Dragging files or folders onto the Files panel (or choosing **Upload**)
  streams them in chunks to the active host's workspace over the daemon RPC.
- Disconnecting detaches this desktop without deleting daemon data or
  ending live terminals. Removing a saved connection also disables its
  next-launch reconnect. Disconnecting alone lasts for this app session.
- App preferences and the window frame/selection use the local `app.json`
  and `state.json`. Each daemon stores its own project list in `projects.json`.
  Terminal layouts live in the desktop's `terminal-layouts.json`.
- Daemon settings control this computer's listener.

`WAKU_CONNECTION` (a saved id, `wsl:<distro>`, or `ssh:<Host alias>`) adds a
host at launch alongside the local daemon and the saved connections. The
legacy `active` choice remains accepted as an additional launch connection.
There are no separate connection windows or new `state.<id>.json` files.

```jsonc
// connections.json
{
  "connections": [
    { "id": "wsl:Ubuntu-24.04", "name": "WSL · Ubuntu-24.04",
      "kind": { "type": "wsl", "distro": "Ubuntu-24.04" } },
    { "id": "ssh:3f2a…", "name": "SSH · build",
      "kind": { "type": "ssh", "target": { "type": "configHost", "host": "build" } } }
  ],
  "active": "wsl:Ubuntu-24.04"
}
```

SSH targets are either `configHost` (an alias) or `direct` (`hostname`,
`port`, `user`, `identityFile`, `proxyJump`). `authMethod` is `agent`
(default), `key` (requires `identityFile`, offered exclusively), or
`password`. Passwords live in the system credential store under the
connection id; ssh reads them back by launching Narel itself as
`SSH_ASKPASS`, so they never appear on a command line or in a file.

## Connecting to an existing terminal workspace

Connect over SSH as the same OS user and open the same project directory.
When the bridge finds the host desktop's compatible resident daemon, Narel
attaches to its live terminal sessions, including running CLI agents. WSL
works the same way **inside the same distribution**, not across the boundary
to the Windows desktop. No additional network listener is required.

On first opening the workspace, Narel uses the host's last saved tabs,
splits and active panes. This is not continuous layout sync. If the host
has no matching layout or runs an older daemon, Narel tries this desktop's
saved IDs, then live terminals started in the workspace root. For nested
directories use **Restore workspace terminals**. Terminals started outside
Narel are not imported.

Both desktops send input to the same shell and see its output. **End terminal
session** ends it for both. On a supporting daemon, the local desktop
controls terminal size and theme while attached; full-screen applications
may look different in a smaller remote window.

Install the command-line tools you want to use in a remote terminal
**on the remote host**.

### Opening workspaces from the command line

You can open a remote folder from your local machine or from a shell running on
the remote host itself.

**From your local machine:** pass `--host` with a saved SSH alias
(`ssh:<alias>`) or WSL distribution (`wsl:<distro>`):

```sh
narel --host ssh:build /srv/app
narel --host ssh:build ~/projects/api
narel --host wsl:Ubuntu-24.04 ~/src/app
```

If Narel is already running, it routes the request to that host (connecting it
first if needed) and focuses the window; otherwise it launches Narel, connects
the host, and opens the workspace once its snapshot loads.

**From inside a connected SSH or WSL host:**

- **Narel's built-in remote terminal** injects the remote CLI directory onto
  `PATH` automatically, so `narel .` and `narel /path/to/project` work out of
  the box.
- **External SSH or WSL terminals** find `narel` in `~/.local/bin`
  after the desktop connects to that host once. `narel-daemon bridge` stages
  the CLI shim at `~/.cache/narel/server/bin/narel` (Unix) or
  `%USERPROFILE%\.cache\narel\server\bin\narel.cmd` alongside a
  POSIX `narel` script for Git Bash (Windows SSH hosts). A release
  bridge links the Unix shim into `~/.local/bin` without replacing any other
  `narel` already there. Development builds stage under
  `~/.cache/narel-dev/server` and do not touch `~/.local/bin`, so a dev daemon
  never shadows the released CLI. If `~/.local/bin` is not on your `PATH`, add
  it, or link the shim somewhere that is:

  ```sh
  mkdir -p ~/.local/bin
  ln -sf ~/.cache/narel/server/bin/narel ~/.local/bin/narel
  ```

  On Windows WSL, the Linux shim avoids invoking the Windows `narel.exe` over
  WSL interop.

- **Desktop connection required:** running `narel` on a remote host talks to
  that host's daemon and forwards the open request to the connected desktop
  app. The Narel desktop app must be currently connected to that host;
  otherwise `narel` prints an error to stderr and exits non-zero.

### Markdown images

Markdown images load from the host that owns the document, the way VS Code's
Markdown preview loads them over Remote-SSH. `src/md/image_path.rs` resolves
the URL to a path in that host's syntax, and `src/app/markdown_images.rs` reads
the bytes with the daemon's `ReadFileChunk` as a GPUI asset load, so nothing is
read from the desktop's disk and no frame waits on the network.

The preview resolves relative paths from the file's directory. For paths
starting with `/`, it tries the workspace root, then the absolute host path.

`file://` URLs and Windows drive paths are absolute paths. `data:` URLs decode
in place. `http(s)` images are never fetched, and neither are `~` paths; they
show their URL instead, as does any image that fails to load or exceeds
20 MB. Loads are cached per host connection, so an image that changes on disk,
or appears after a failed load, shows again after a reconnect or relaunch.

## Development

On Windows, `bun ./scripts/dev.ts` also builds a Linux daemon inside WSL
after every daemon build and copies it to `target/remote-dev/`, where debug
builds find it without any environment variable. The build targets
`*-unknown-linux-musl` first — the same static daemon release packages
carry, so it also runs on SSH hosts whose glibc is older than the WSL
distribution's — and falls back to the distribution's glibc-linked build
when no musl toolchain is available (`sudo apt-get install musl-tools`
provides one; WSL connections run either build). The WSL distribution needs
a Rust toolchain (`~/.cargo/env` is sourced). It uses the default
distribution; set `WAKU_DEV_WSL_DISTRO` to pick another, or
`WAKU_DEV_SKIP_WSL_DAEMON=1` to skip it. The build runs beside the watcher,
so the first WSL connection after an edit may install the previous daemon
until the log reports `WSL daemon ready`.

Without the watcher, build it by hand:

```sh
# in WSL
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_DIR=$HOME/.cache/waku-target cargo build -p waku-daemon --bin narel-daemon --target x86_64-unknown-linux-musl
cp ~/.cache/waku-target/x86_64-unknown-linux-musl/debug/narel-daemon /mnt/c/path/to/waku/target/remote-dev/narel-daemon-linux-x86_64
```

```sh
# on Windows
cargo run -p waku-client --example remote_connect -- wsl:Ubuntu-24.04 --drop
```

On Windows the dev profile builds `gpui_windows` without debug assertions
(see `Cargo.toml`): with them GPUI requests the D3D11 debug layer, which fails
on some machines and keeps the debug app from starting.

`remote_connect` installs or reuses the daemon, lists the remote home
directory, and with `--drop` kills the remote bridge to confirm the
supervisor reconnects to the same daemon.

Remote state lives in `~/.cache/narel[-dev]/server/` on Unix and
`%USERPROFILE%\.cache\narel[-dev]\server\` on Windows: `narel-daemon` (or
`narel-daemon.exe`), `bin/narel` (or `bin/narel.cmd` and `bin/narel` on Windows),
`daemon.json`, `daemon.lock`, and `daemon.log` (the daemon's stderr).

## Mobile Remote Access (VPS + Caddy + `ssh -R`)

Narel includes an embedded remote gateway (`127.0.0.1:17420`) that exposes
CLI terminal sessions from your desktop and connected WSL/SSH hosts to the
native Android client over a single HTTPS/WSS endpoint. The gateway binds only
to loopback, rejects browser `Origin` headers, and never exposes file-tree,
editor, Git, or host credential APIs.

### 1. Reverse proxy on your VPS (Caddy)

Point a DNS record (for example `narel.example.com`) at your VPS and configure
Caddy to terminate TLS, forward WebSockets, pass the real client IP via
`X-Forwarded-For`, and keep idle/read/write timeouts above the gateway's 75s
heartbeat window:

```caddyfile
narel.example.com {
    reverse_proxy 127.0.0.1:17420 {
        # Keep WebSocket streams responsive and alive past the 75s idle timeout.
        flush_interval -1
        header_up X-Forwarded-For {remote_host}
        transport http {
            read_timeout 120s
            write_timeout 120s
            dial_timeout 10s
        }
    }
}
```

Reload Caddy after saving (`sudo systemctl reload caddy`).

### 2. Reverse SSH tunnel from your desktop to the VPS

Forward port `17420` on the VPS loopback back to the desktop's embedded
gateway. Use `ServerAliveInterval` and `ServerAliveCountMax` so dead NAT
sessions are detected and recycled cleanly:

```sh
ssh -N \
  -o ExitOnForwardFailure=yes \
  -o ServerAliveInterval=30 \
  -o ServerAliveCountMax=3 \
  -R 127.0.0.1:17420:127.0.0.1:17420 \
  user@your-vps.example.com
```

### 3. Configure and pair your mobile device

1. In Narel desktop, open **Settings → Remote Gateway**.
2. Set **Port** to `17420`, **Public HTTPS URL** to `https://narel.example.com`,
   and **Trusted proxy header** to `X-Forwarded-For` (so auth-failure rate
   limiting keys on real client IPs behind Caddy).
3. Optionally enable **Prevent system sleep** so the desktop stays awake while
   the gateway is active, then click **Apply** and toggle **Enable Remote
   Gateway** on.
4. Under **Pair new device**, choose **Read-only** or **Full** access (note
   that **Full** grants interactive OS shell input on allowed hosts) and click
   **Open 5-minute pairing window**.
5. Scan the displayed QR code (or paste the `narel-pair://v1?...` URI) in the
   Narel Android app. Pairing secrets are single-use and automatically trip
   closed after 5 failed attempts; paired devices can be revoked immediately
   from the **Paired devices** list.

> **Headless smoke test:** To test the VPS + Caddy + `ssh -R` pipeline without
> launching the desktop GUI, run:
>
> ```sh
> cargo run -p waku-gateway --bin narel-gateway -- \
>   --port 17420 \
>   --public-url https://narel.example.com \
>   --trusted-proxy-header X-Forwarded-For \
>   --open-pairing
> ```

## Current limitations

- The **Open in** menu for desktop applications is available only for local
  projects. Appearance settings apply across hosts.
- Terminal output produced while a connection is down is replayed from the
  daemon's in-memory scrollback ring buffer (older output beyond the ring
  capacity is dropped while the shell keeps running on the host).
- Hosts can be Linux, macOS, or Windows on x86_64 or aarch64, but a Windows
  host needs a `narel-daemon-windows-<arch>.exe` for that architecture. The
  Windows x64 package carries one; the current release workflow does not
  build a Windows ARM64 daemon. For full mouse tracking on a remote Windows
  host, stage Microsoft's `conpty.dll` and `OpenConsole.exe` beside that
  daemon; the Windows x64 package includes them and deployment uploads them
  automatically when present.
- On Windows, keeping the daemon alive after the SSH session closes depends
  on the OpenSSH job object allowing `CREATE_BREAKAWAY_FROM_JOB`. When it
  does not, the fallback process is stopped with the session.
- `StrictHostKeyChecking=accept-new` trusts a new SSH host on first use and
  refuses a changed key; fix `known_hosts` in a terminal.
- On Linux desktops, SSH passwords use the kernel keyring and do not survive
  a reboot; prefer ssh-agent or key authentication there.
