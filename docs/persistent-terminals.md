# Persistent terminals

Terminal processes belong to the daemon on their host (including local
Windows ConPTY sessions). Switching workspaces, hiding a panel,
closing a terminal tab, and quitting the desktop detach views. They do not
terminate the shell. Use **End terminal session** in the terminal menu to
stop it. **Restore workspace terminals** in the command palette reattaches
detached live sessions belonging to the selected host and workspace.

The desktop saves terminal IDs, host/workspace ownership, split weights,
active panes and panel visibility in `terminal-layouts.json` beside the
desktop's `state.json`. Disconnecting or reconnecting a host detaches its
views without discarding these saved layouts. Normal exit flushes pending
layout changes. Restoring a saved ID attaches the daemon's live session; an
exited or missing terminal
is restarted once as a fresh shell in that pane, and a shell that dies again
stays exited. A crash may lose the latest second of layout changes;
the restore command can still discover the daemon's live terminals.

When a remote desktop connects to the same resident daemon, it can
[attach to the host's live tabs and splits](remote.md#connecting-to-an-existing-terminal-workspace).
It does not start a new shell for a missing pane from the host's layout.

The local daemon writes a resident listener record beside that file and
outlives its launching desktop. Credentials remain owner-local. Reconnection
never kills an unreachable daemon. Daemon upgrades are deferred while live
terminals exist; an incompatible protocol requires explicitly ending old
sessions first. After the last client disconnects, the default idle timeout
is 30 minutes. A shell with active child processes can defer idle exit up to
two hours from disconnect. A desktop update is not a substitute for a
long-running job supervisor.

Each terminal maintains an independent byte offset and a 2 MiB replay window.
Attach subscribes before requesting recovery, re-arms the live output stream so
typed input echoes again, and the renderer discards bytes already included in
the snapshot. A short disconnect replays exact missing bytes. Fresh attachments
and evicted cursors receive a reconstructed screen and up to 2,000 lines of
readable scrollback; scrollback formatting is not retained in this fallback.
The fallback supports common VT screen modes and kitty keyboard state, but is
not a full serialization of every Alacritty extension. Input is never retried
after a network failure. Device queries are answered by the daemon, so an
unattached program does not wait for a desktop renderer to reply. A shell exit
retires its runtime and PTY I/O workers while retaining the reconstructed final
screen; closing the exited pane removes the retained daemon record.

Terminal processes can survive network failures and desktop restarts.
A daemon crash or host reboot ends those processes.
