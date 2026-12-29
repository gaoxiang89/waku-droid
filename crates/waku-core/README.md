# waku-core

`waku-core` is Narel's daemon runtime. It manages terminals, workspace file
operations, Git, and the host's project catalog. The `narel-daemon` binary
runs `serve` with a `WakuBackend`. The desktop connects through
[`waku-client`](../waku-client) using the versioned JSON messages in
[`waku-protocol`](../waku-protocol).

The transport is an authenticated WebSocket (loopback by default). Requests
have stable UUIDs for idempotency. Terminal events carry sequence numbers
and runtime IDs. Each terminal has a separate byte buffer for
[recovering output after a disconnect](../../docs/persistent-terminals.md).

Each daemon stores its project catalog in `projects.json` under its data
directory. It imports projects from a previous Narel `app.db` once and
leaves the original database in place. The desktop stores preferences in
`~/.narel/app.json` for release builds and `temp/app.json` during development.
