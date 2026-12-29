# waku-daemon

The `waku-daemon` crate builds `narel-daemon`. It owns the project catalog,
terminal processes, file operations, and Git commands for one host. It
defaults to a loopback-only listener, authenticates clients with
`WAKU_DAEMON_TOKEN`, and prints one JSON readiness record to stdout
containing its address, protocol version, and process ID.

```text
WAKU_DAEMON_TOKEN=<secret> narel-daemon --bind 127.0.0.1:0 [--parent-pid PID] [--allow-origin ORIGIN]...
```

Narel supervises the local daemon. Debug builds use the feature-gated
`narel-debug-daemon` target, so daemon-only changes can be built independently.
Release distributions place `narel-daemon` beside the desktop executable.
For remote deployment and reconnection, see [Remote hosts](../../docs/remote.md).

The token grants a trusted client full control across all workspaces.
Browser handshakes are rejected unless their exact
Origin was supplied with `--allow-origin`; native clients send no Origin. A
non-loopback bind is refused unless `--allow-non-loopback` is also present.
Narel adds that flag only after the user enables exposure in Settings →
Daemon. The daemon does not terminate TLS itself. For access outside a private
network, put a trusted TLS proxy or tunnel in front of it and use `wss://`. Do
not give the daemon token to untrusted page JavaScript.
