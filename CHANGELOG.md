# Changelog

All notable changes to Waku. This file is the **source of truth for the release
notes shown in the in-app updater**: [`scripts/release.ts`](scripts/release.ts)
extracts the section whose heading matches the version being released
(`MARKETING_VERSION`) and publishes it next to the update, so Sparkle shows it in
the update prompt.

Format follows [Keep a Changelog](https://keepachangelog.com). Add a new
`## [<version>]` section at the top for each release, matching the version you
set in the Xcode project.

Write release notes for the final product users receive, not the development
history. When a feature is still unreleased, fold its fixes and refinements into
the original feature bullet instead of adding separate entries for them.

## [Unreleased]

## [0.1.77]

- Add structured Antigravity (`agy acp`) and Codex (`codex app-server`) agent conversations in the Android client across local, WSL, and SSH hosts, with device-scoped transcript persistence, session resumption, interactive permission approvals, model and approval mode switching, native image and file attachments, and collapsible tool-call timelines.
- Add slash command discovery and autocomplete in mobile agent chat, supporting provider commands, Codex skills, `/compact`, `/review`, and `/model`.
- Include signed Android release APKs in release builds with consistent signing across updates.

## [0.1.76]

- Redesign the Android client with an Obsidian theme, bundled JetBrains Mono typography, cleaner session and path formatting, and refreshed terminal, sessions, settings, and QR scanner screens.
- Improve Android terminal viewing and readability: automatically fit uncontrolled writable sessions to the phone screen, natively scale narrow desktop split panes to fill mobile width, follow the cursor during output, brighten secondary ANSI text, and filter unsupported Kitty keyboard protocol sequences.
- Refine the mobile quick-action keybar with uniform touch targets, horizontal scroll edge fading, keyboard and accessibility navigation, a dedicated Enter key, and scroll-to-bottom tracking, while preventing emulator device queries from echoing back as terminal input.

## [0.1.75]

- Add an embedded remote gateway in Settings with QR code pairing and a native Android client to monitor and interact with live terminal sessions across local, WSL, and SSH hosts.
- Preserve running terminal sessions across compatible Windows updates by staging the daemon and ConPTY in versioned directories, and share live host sessions without resizing the desktop terminal.
- Link file previews to terminal panes: pin previews, insert file and diff references without auto-submitting, route notifications to the exact pane, preserve reading position across refreshes, and prompt before overwriting external edits.
- Improve terminal responsiveness and output recovery by flushing unfinished synchronized updates, recovering missed output on congested streams, prioritizing input echoes, and reusing unchanged rows.

## [0.1.74]

- Bundle ConPTY on Windows so terminal apps that use mouse reporting (such as Claude Code and other TUI tools) work correctly.

## [0.1.73]

- Eliminate the black flash when loading HTML, PDF, and browser previews on Windows, and smooth preview startup and resizing.
- Speed up PDF preview loading, keep the SVG preview visible while a file is mid-edit, refine split preview toggle transitions, and hide unsupported find options in HTML previews.

## [0.1.72]

- Add per-tab side-by-side split preview for Markdown, HTML, SVG, and CSV/TSV files, updating live as you edit.
- Preview the first and last 256 KB of files larger than 8 MiB instead of refusing to open them.
- Find text with Ctrl+F in Word, Excel, CSV/TSV, and HTML previews, and keep each tab's scroll position, Markdown preview, CSV grid, and Office preview when switching tabs.
- Undo changes for a single file from Review, with confirmation and snapshot checks that keep the action bound to the changes you saw.
- Upgrade image and SVG previews with interactive zoom, pan, and fullscreen, and add Back, Home, and DevTools controls to HTML previews.
- Improve PDF preview with a virtual origin, automatic refresh on file changes, and PDF find; refresh HTML previews on save or disk changes.
- Upgrade Word previews to continuous scrolling with nested lists and strikethrough, add clickable Excel sheet tabs, and open CSV/TSV files as tables.
- Show the text encoding in the file toolbar, replace read-only preview errors with an actionable card, and release closed file editors and previews.

## [0.1.71]

- Preview HTML files (.html, .htm) directly in the file panel on Windows, loading relative stylesheets, scripts, and images from local or remote workspaces and previewing unsaved edits.
- Find text inside rendered Markdown previews, with keyboard navigation and selection copy.
- Render GFM callouts, YAML frontmatter, footnotes, `<details>` blocks, inline HTML tags, and `\(...\)` math in Markdown previews.
- Toggle code block wrapping, highlight Lua and ten additional languages, and copy tables as TSV.

## [0.1.70]

- Zoom and pan images in Markdown previews.
- Edit legacy-encoded text files (GBK/GB18030, Big5, Shift_JIS, EUC-JP, EUC-KR, Windows-1251/1252, and UTF-16) and save them in their original encoding.
- Resolve relative links and images in Markdown previews against the document's directory.
- Copy selected diff text in Review and Git commit views with Ctrl+C or the right-click menu.
- Show the app version and provenance in Settings.

## [0.1.69]

- Preview images directly in the file panel for local, WSL, and SSH projects. Switch between an SVG preview and its editable source, including unsaved changes.
- Open Excel workbooks (.xlsx) in a read-only grid. Switch worksheets, navigate with the keyboard, and copy cell values. Formulas show their saved results when available.
- Read Word documents (.docx) with headings, lists, tables, links, and embedded images. Long documents are split into sections. Use Refresh to reload an Office file after it changes.

## [0.1.68]

- Open projects directly in the terminal. Keep the project sidebar, split terminals, file browser and editor, Git graph, changes, and browser panels available alongside it.
- Manage local, WSL, and SSH projects with separate project lists and terminal layouts. Existing projects are imported from the previous database. Refreshing the project list keeps your active terminal and editor tabs open.
- Open Settings from the sidebar or command palette without a crash. Use the arrow keys to navigate filtered settings and Ctrl+J to focus the main terminal.
- Remove built-in AI chat, ACP and provider integrations, chat history views, Computer Use, and the JavaScript REPL. Agent CLIs can still run directly in the terminal.

**Before updating**, finish important commands in local and remote terminals. The new protocol requires replacing older daemons, which can interrupt running shells.

## [0.1.67]

- Copy terminal text to the clipboard as soon as you release a mouse selection, ignoring jittered clicks so focusing the window or a stray click cannot overwrite the clipboard, and reset leaked focus reporting when a command returns to the prompt
- Answer terminal color queries (OSC 4/10/11/12) on the daemon from the desktop's active palette, so CLIs and pagers that probe colors resolve instantly over high-latency remote connections instead of timing out or leaving late replies in the shell prompt
- Install OSC 133 shell integration automatically for zsh and bash terminals, so command boundaries, exit codes, and working directories work without editing your dotfiles
- Clear leaked focus reporting when a full-screen TUI leaves the alternate screen, so the next prompt keeps receiving focus events

## [0.1.66]

- Manage uncommitted work from the Git graph: staged and unstaged files are grouped, each file can be staged, unstaged, or discarded inline, and the commit button opens the dialog with staged files or with all changes when nothing is staged
- Commit, stage all, or unstage all from the uncommitted-changes menu
- Keep Terminal-first as a saved launch preference instead of rewriting it when you show chat, start a task, or close the last terminal tab; limit it to real projects, open chat on explicit task navigation, switch terminal workspaces from sidebar project headers, and block branch switches while a session on that checkout is busy
- Fix Escape and modified keys on Windows when an IME is active: clear stale composition state, stop advertising the Kitty keyboard protocol to ConPTY sessions, and encode `Ctrl+Enter` and `Alt+Escape` correctly

## [0.1.65]

- Open workspaces directly into the terminal from Settings > General or the command palette. The header button and Cmd/Ctrl+J only switch the current view, so showing chat, starting a task, or splitting the transcript keeps Terminal-first for the next launch. Provider, billing, skill, and autocomplete probes wait until the chat column is on screen
- Find in the terminal with `Cmd+F` on macOS or `Ctrl+Shift+F` on Windows and Linux: search the screen and scrollback, step through matches that wrap around, and keep highlights current as output arrives
- Surface shell-integration command results: show a failed exit code in the terminal tab, and notify when a command that ran at least ten seconds finishes while the terminal is not focused
- Keep ConPTY's win32-input-mode after a terminal screen is reconstructed, so `Shift+Enter` and other modified keys are still delivered correctly
- Bundle the Computer Use extension and license in the opt-in Windows installer
- Let a resident daemon exit once its terminals go idle instead of treating every open shell as live work, while capping unattended busy terminals
- Stop the exit timeout from cutting off daemon cleanup, and replace a deferred daemon automatically when its live work finishes instead of reporting the mismatch on every launch

## [0.1.64]

- Fix reopening Narel failing with "a sandboxed resident daemon is still exiting": the desktop now drains queued events and waits for the daemon's reply before closing the shutdown connection, and the daemon records the shutdown before replying, so a reset connection can no longer leave it running
- Replace a resident daemon that will not exit instead of reporting the error on every launch, while reusing one whose terminals still have live work

## [0.1.63]

- Make the chat split fully keyboard-operable and persistent: focus either pane with `Cmd/Ctrl+Alt+Left/Right`, the View menu, or the command palette, resize the divider by drag or keyboard and double-click it to split evenly, swap or close a pane, route search, drops, and shortcuts to the pane that owns them, and restore the split layout and ratio across restarts
- Copy and paste in the terminal with each platform's own shortcuts, including the top-bar Edit menu's Copy, Paste, and Select All: `Cmd+C/V` on macOS, `Ctrl+Shift+C/V` on Linux with `Ctrl+C` kept for SIGINT, and `Ctrl+V`, `Ctrl+Insert`, and `Shift+Insert` on Windows
- Paste files and folders into local and remote terminals: SSH and WSL terminals upload ordinary files and whole directories instead of skipping them, copied file paths take priority over their bitmap preview, and BMP and TIFF images re-encode to PNG on every platform
- Harden terminal paste: reject text above 16 MiB with a notice, send long pastes in 64 KiB chunks without splitting multi-byte characters, normalize line endings, and strip C1 escape sequences from bracketed paste

## [0.1.62]

- Keep every pending approval and question from an agent answerable at once: parallel permission requests and elicitation forms queue per session instead of replacing each other, each answer reaches the session and request it belongs to, and the session keeps its waiting state until the queue is empty
- Validate the agent's initialize handshake before trusting its capabilities, gate prompts during startup and lost-session recovery, and reapply Antigravity's access mode after a reconnect
- Maximize and restore the bottom terminal panel from its header button, the View menu, the command palette, or `Shift+Esc`, expanding it across the workspace area while keeping the sidebar and top bar accessible

## [0.1.61]

- Maximize and restore the bottom terminal panel from its header button, the View menu, the command palette, or `Shift+Esc`, expanding it across the workspace area while keeping the sidebar and top bar accessible

## [0.1.60]

- Show two conversations side by side in a chat split view: open a split from the header button, `Ctrl/Cmd+\`, the command palette, the View menu, the sidebar "Open in Split View" action, or `Ctrl/Cmd+click` on a task, with the focused pane driving the header, right panel, and bottom panel
- Harden Files panel uploads, downloads, and editing: write uploaded and edited files atomically, preserve existing nested files and folders when overwriting uploads, detect external edits before saving, refuse to open oversized, binary, or non-UTF-8 files in the editor, and reject Windows reserved or case-colliding names before starting folder downloads
- Improve Files tree links and renames: treat directory symlinks and Windows junctions as folders, delete them as links, allow case-only renames on case-insensitive filesystems, and keep expanded subfolders open after renaming a folder
- Drag files and folders from the Files panel straight into Explorer or the desktop on Windows: local workspaces copy the real files, and SSH/WSL workspaces stream them from the daemon with Explorer's own progress dialog
- Detect a daemon from another Narel version when connecting instead of running against it; the desktop replaces a stale local or remote daemon or reports the mismatch at the handshake. The desktop, daemon, mobile, and web clients must run the same version.

## [0.1.59]

- Detect a daemon from another Narel version when connecting instead of running against it: folder downloads no longer fail with "the daemon could not parse this request" when a local or remote host still runs an older resident daemon, and the desktop replaces a stale daemon or reports the mismatch at the handshake. The desktop, daemon, mobile, and web clients must run the same version.

## [0.1.58]

- Download folders from the Files panel in local, SSH, and WSL workspaces. Choose a local destination, track progress, and cancel the transfer if needed. Downloads preserve nested and empty folders, skip symbolic links, and protect existing destination folders from being overwritten.

## [0.1.57]

- Harden multi-device sync and daemon exposure: rebind resident daemons when changing network exposure or allowed origins, restrict shutdown to loopback peers, prevent stale state overwrites after session rewind, sync steer-accepted state and atomic queued-message claims across desktop, web, and mobile, and persist daemon-side reduced turns while offline
- Improve persistent terminals and remote connections: harden Windows terminal recovery and unify local/SSH daemon routing, preserve split terminals across directory changes and mobile sheet switches, allow respawning exited terminals on a new working directory, and harden SSH ProxyJump authentication and live supervisor updates
- Make Antigravity plan-usage fetching strictly manual-only (triggered only by explicit Check/Refresh controls or `/usage`, `/quota`, `/credits`), guard usage probes against interactive OAuth prompts, and read Antigravity skills directly from disk

## [0.1.56]

- Import an existing Waku installation on first launch: missing files under `~/.waku` and `%LOCALAPPDATA%\Waku` are copied into Narel while originals stay untouched, `app.db` is snapshotted through SQLite, Narel files are never overwritten, and Waku's SSH credential entry is read as a fallback without being deleted
- Let Waku and Narel coexist on Windows: Narel Setup detects a Waku installation in the target folder (including a silent update's `/DIR`) and installs into an independent `Narel` or `Narel-N` folder instead of overwriting Waku
- Bridge `/usage` for Codex from the composer to the account usage view, and keep model discovery, discovery errors, account probes, and usage history scoped to the host and account that produced them; changing accounts refreshes that account's models
- Remove anonymous usage analytics entirely — no telemetry client, no "Share anonymous usage data" setting, and no analytics credentials embedded in release builds
- Stop ACP permission and elicitation prompts from deadlocking on the permission lock before replying, and send invalid elicitation answers back to the agent for correction
- Refresh the Antigravity swarm roster when a member's derived status changes without any transcript write (for example an error aging into failed), serialize stopped members for protocol 13 peers, and read completion markers from the whole append-only board
- Keep large activity detail sections off the UI thread, scope command catalogs, plan usage, and resume de-duplication to the producing host/account/config, and fix multi-byte MCP tool-name parsing

## [0.1.55]

- Rebrand executables, app identifiers, installers, and user data/cache paths from Waku to Narel across desktop (`narel`), CLI (`bin/narel`), daemon (`narel-daemon`), JS REPL (`narel_js_repl`), Computer Use helper (`narel_computer_use`), updater (`narel-updater`), `~/.narel`, and `~/.cache/narel`, dropping legacy `waku` executable aliases and install directories so existing Waku installations can be uninstalled cleanly without affecting Narel

## [0.1.54]

- Expand Antigravity support with slash commands (`/boost`, `/swarm`, `/plan`, `/usage`, `/quota`, `/credits`, `/model`, `/effort`), Swarm Board and Hive honeycomb visualization with timeline replay, branch fork and turn rewind, multi-account profiles, live quota and token/cost usage history, Windows native session listing, and `agy` 1.5 error reporting
- Improve Factory Droid integration with sessionless model discovery, local slash commands (`/model`, `/reasoning`, `/effort`, `/autonomy`, `/new`, `/clear`), autonomy badges, refined tool activity and spec approval handling, and capability-gated rollback and fork actions across desktop, web, and mobile
- Harden ACP and Swarm lifecycle reliability with bounded initialize/cancel timeouts, `@`-mention path confinement, preserved failed tool-call states, and improved Swarm detection and persistence
- Retire exited PTY runtimes cleanly on shell exit, preserve panel layouts across host disconnects while surfacing remote terminal failures, and symlink the release `waku` CLI shim into `~/.local/bin` on Unix

## [0.1.53]

- Open workspaces from a terminal with the new `waku` command: `waku .`, `waku <path>`, and `waku --host ssh:<alias>` / `wsl:<distro> <path>` focus a running window (or launch Waku) and open the folder locally or on a remote host. The Windows installer adds `bin\` to the user `PATH` by default, Linux installs link `waku` onto `PATH`, and `waku-daemon bridge` stages a remote `waku` shim for connected SSH and WSL hosts
- Reconnecting to a terminal now restores the screen it actually shows: colors, styles, wide characters, scrollback, cursor and terminal modes, the alternate screen with its working directory, and the window title. Detached terminals answer cursor, device-status, and kitty-keyboard queries, and output inside a synchronized update no longer stalls the recovery snapshot
- Collapse duplicate connections when several saved SSH or WSL routes reach the same daemon: reuse the live connection (or replace a disconnected one) instead of opening a second host, retarget pending workspace opens, and keep automatic reconnect from reporting an "already connected" toast for every route
- Replace the vt100 shadow parser that could panic when a wide character crossed a shrinking resize with an `alacritty_terminal`-backed emulator, isolating shadow updates and snapshots so terminal recovery cannot crash the daemon

## [0.1.52]

- Prevent sidebar pin, archive, or rename on unopened sessions from wiping saved conversation transcripts, and validate provider config paths and file permissions on the daemon
- Enforce workspace boundaries and permission prompts for ACP file/terminal operations and `@path` mentions, align Claude and DeepSeek `AutoAcceptEdits` permissions with user approval for non-edit actions, and support mid-session `reasoning_effort` updates on Claude
- Fix Windows cancellation and error/stop-reason turn completion on Amp, clean up Windows and Unix provider child process trees reliably across Claude, Codex, DeepSeek, OpenCode, Pi, and Computer Use, and harden usage polling behind HTTP proxies
- Improve desktop responsiveness and keyboard accessibility: move periodic session saves and startup SSH connection/keychain checks off the UI thread, eliminate per-frame home-directory lookups on the Usage page, prevent stale provider probes from overwriting newer settings, and add keyboard navigation across Settings, Usage, Composer, and Command Palette

## [0.1.51]

- Paste an image once: when the clipboard offers the same picture in more than one format, the composer stages a single attachment instead of the file plus its raw bytes
- Keep sessions alive across daemon upgrades: a daemon left running from before a protocol change is now asked to shut down over its own protocol and replaced instead of failing the handshake, and the Windows installer launches only after the local daemon has stopped so the update can no longer race the daemon teardown
- Only act on a recorded daemon pid after confirming the process is still `waku-daemon`, so a recycled pid is never signaled, and report a failed local daemon start in a dialog on Windows instead of dying silently
- Show Droid's actual logo wherever the provider is listed, and keep the model chip from resizing when a busy session locks the model picker

## [0.1.50]

- Drag and drop or upload files and folders into the Files sidebar across local and remote (SSH/WSL) workspaces: hover highlights the target folder or workspace root, prompts before replacing existing entries, streams chunks over the daemon RPC with a live progress and cancel card, and supports keyboard upload via the toolbar button, context menu, and paste (`Ctrl+V` / `Cmd+V`)

## [0.1.49]

- Connect to remote Windows hosts over SSH: Waku probes available Windows shells (PowerShell, cmd.exe, Git Bash, MSYS, Cygwin), deploys and starts `waku-daemon` without keeping the SSH transport open, secures daemon credentials with owner-only ACLs, and handles Windows drive and UNC paths when browsing or opening remote workspaces
- Manage SSH connections and credentials from Settings: configure hosts with password or encrypted-key passphrase authentication (with masked password inputs, ProxyJump, key file picker, credential edit/clear, and disconnect/reconnect controls) and navigate the remote folder picker from the keyboard
- Improve cross-OS path handling and Windows process containment: handle Windows and POSIX paths cleanly across remote terminals (OSC 7, `file://`, drive/UNC links), attachments, markdown images, sidebar, settings, and commit dialogs, and contain Windows `ssh` and `wsl` child processes in Job Objects so they clean up reliably on exit or update

## [0.1.48]

- Make Git Graph branches easy to read at a glance: branch and tag capsules now sit ahead of each commit subject along the graph divider, match their lane colors, and combine synced local and remote branches into one pill with a toolbar jump menu for branches and tags
- Scale the Git Graph column with the panel and window: widening the Git Graph panel expands lane spacing and node proportions automatically, with a draggable column divider (double-click to reset) and cleaner rounded metro connectors with crossing bridges
- Improve Git Graph commit filtering and detail headers: typing in the filter box jumps to matching commits with match counts and Enter/Shift+Enter navigation, and commit headers now display their branch and tag capsules

## [0.1.47]

- Stop a turn that failed before answering from looking finished: when Antigravity aborts after an executor or trajectory-store error, Waku shows the provider's own error from its server log instead of an empty reply, and finds the CLI where the Windows installer places it
- Keep imported sessions imported: after a restart, Waku no longer offers native conversations you already imported as new sessions
- List your Droid models without a probe session: discovery reads the installed CLI's catalog, including custom models and their reasoning levels, instead of starting a throwaway session in your account
- Keep provider CLIs working after Waku has run inside an agent sandbox: a resident background service that inherited the sandbox's file restriction is replaced rather than reused across sessions

## [0.1.46]

- See how fast the model is writing: the live turn shows an estimated tokens-per-second rate beside its working indicator, and each finished turn keeps its average in the "Worked for" summary. The estimate comes from streamed text and reasoning, so tool-call pauses do not drag it down

## [0.1.45]

- Add Google Antigravity as a coding agent through the installed `agy` CLI and its ACP server, using the Google sign-in `agy` already has
- Pick Antigravity's account models and thinking level: Waku reads the available model families, keeps each family's own effort choices, and maps saved variant ids onto the family and level the CLI accepts
- Answer Antigravity's multiple-choice questions above the composer, including under Full access, and show the provider's warning when an Allow always answer carries one
- Recover turns Antigravity reports as successful when the provider actually returned an API or quota error, with a localized message instead of a misleading answer
- Resume Antigravity tasks with their conversation intact, and import their native session history alongside the other ACP agents

## [0.1.44]

- Switch agents mid-task between turns: pick a different coding agent at any point without restarting the task. The transcript, workspace files, queued follow-ups, and checkpoints all stay intact
- Context handoff across agents: when switching to a different agent, the incoming model receives a tailored summary of earlier turns, executed commands, and modified files within its available context budget
- Separate conversation history per agent: each provider maintains its own resume cursor, so switching back to a previous agent resumes its native session rather than starting from scratch
- Agent attribution and independent rewinds: mixed transcripts clearly label each assistant response with its agent, and rewinding or forking a turn counts only the active agent's turns without corrupting other providers' history
- Consolidate navigation with a prominent "New Task" button in the sidebar header

## [0.1.43]

- Keep terminal text on its grid: CJK, emoji, and Nerd Font icons no longer push the rest of the line sideways, so the cursor, the selection, and the IME candidate window stay where the text actually is. Box-drawing and block characters are drawn as exact geometry, so TUI borders and panels meet without seams, and the bundled icon font renders on Windows and Linux without installing it
- Stop a flooding command from taking the app down with it: terminal output that outruns the connection is dropped and resynchronized instead of closing the socket, so agent turns and other terminals keep running
- Restore a terminal running a full-screen app — `vim`, `htop`, a full-screen agent TUI — with the screen underneath it and the shell's current directory intact
- Cut idle terminal cost: a pane no longer wakes the UI forty times a second while nothing is happening, and the bottom panel no longer rebuilds whenever another part of the window repaints
- Scroll terminal history from the keyboard with Shift+PageUp, Shift+PageDown, Shift+Home, and Shift+End
- Paste safely: pasted text can no longer break out of the paste envelope and run commands
- Read agent terminal output correctly: commands that print non-ASCII text no longer garble it, and the last lines of a command are no longer lost when it exits
- Inherit the whole Windows shell environment from the PowerShell profile, including proxies and toolchain variables beyond `PATH`

## [0.1.42]

- Restore a terminal after reconnect or a desktop restart and keep typing: live output is re-armed on attach, a colliding create no longer silences the existing shell, and Windows ConPTY input survives resize instead of going dead while the snapshot still looks alive. Closing a Windows terminal releases the console, and a terminal still opens when Windows will not let the shell join a job
- Restart a terminal whose shell had exited when the session comes back, and detect a shell that exits on its own on Windows ConPTY so the pane stops claiming to be live
- Move focus between split terminal panes with Alt+arrows, and reach mouse-aware terminal apps with the middle and right buttons. A new split opens in the directory the shell is actually in, and splitting the same way again shares that pane evenly
- Place CJK input-method candidates at the text caret on Windows, link and quote Windows paths with backslashes, and keep colors aligned on CJK text, box drawing, and emoji. File links open at the reported line and column, and beam and underline cursors follow the program
- Typing or pasting while scrolled up returns to the live prompt, and dragging a selection past the edge scrolls the history. On Windows and Linux, Ctrl+C copies when text is selected and still interrupts the shell when it is not
- Cut terminal overhead: a finished terminal frees its replay buffer, output takes one less copy, and snapshot rebuilds stop allocating per cell. Reconnect snapshots no longer pad history with trailing spaces, and very wide terminals can resize past the old column limit

## [0.1.40]

- Refresh the Files panel and the Review diff on their own while you work, using the workspace host's native filesystem events for local, SSH, and WSL workspaces; a workspace that cannot be watched says so and keeps Refresh as the recovery path
- Archive a workspace from its menu to hide it without losing anything, and restore it from the archived-workspaces list in the sidebar options
- Delete a workspace with its Waku session history and drafts after a confirmation that spells out what stays: project files on disk and provider-native history are never touched, and a workspace with running tasks must stop them first
- Show the newest notifications first with the rest a scroll away, keep each row on its own lines as the queue grows, and dismiss an opened notification so the next one moves up into its place

## [0.1.39]

- Add a VS Code-style changed-file tree to the Review panel and the Git commit page: folders sort before files, single-child folder chains merge into one row, and rows show vertical indent guides
- Add tree/list view toggles and collapse-all/expand-all buttons to both changed-file lists, with keyboard operation and localized tooltips (English, Simplified Chinese, Japanese)

## [0.1.38]

- Prompt to end incompatible daemon sessions and upgrade when connecting to a remote host speaking an older protocol version

## [0.1.37]

- Restore terminal sessions across reconnects and desktop restarts, keeping their running processes, output, and pane layout
- Move the New Task button to the conversation toolbar
- Improve Markdown rendering and text selection, including streamed formatting, tables, linked images, and math
- Remove the Environment section and its Git actions from the notification panel

## [0.1.36]

- Collect finished, failed, and waiting tasks, approval and input requests, and terminal alerts in a notification bell in the title bar; click an entry to jump to its task or terminal
- Show images in Markdown — transcripts, the file preview, and skills — loaded from the host the document lives on, so relative, workspace-root, and absolute paths work for SSH and WSL tasks too; web images are not fetched

## [0.1.35]

- Collect the sidebar, bottom terminal, and right panel toggles into a single title bar, and give the Files tree a pane of its own beside the workspace
- Open a commit from the Git graph as a full page — its message, changed files, and diff — with the arrow keys walking the files and Escape or Back returning to history
- Split the right panel's terminal into panes with the same chords, dividers, and context menu as the bottom panel, and keep the pane you clicked as the one splits and closes act on, focusing its neighbor rather than the first pane
- Add terminal output to the composer from the terminal's context menu, carrying the scrollback line numbers the selection came from
- Pin, archive, and collapse tasks in the sidebar, with archived tasks staying searchable
- Update ACP agents for structured diffs, images and other multimodal input, MCP servers, file and terminal access, and forking a session into a new one
- Resolve `~/` links in the transcript against your home directory instead of the workspace
- Close a deleted task's review and background-work tabs from the panel that is currently open

## [0.1.34]

- Right-click uncommitted files in the Git graph to stage, unstage, or discard them, see staged and unstaged badges on each file, and fetch, pull, or pop the last stash from the uncommitted-changes menu
- Create files and folders inline from the Files panel
- Open files at an exact spot: transcript links and the command palette's new Files section accept `:line`, `:line:column`, and `#L42C10` suffixes and land the caret there
- Search workspace files from the command palette and open them in the Files panel
- Keep the Skills and Usage settings pages per connected host, and scope workspace panel state (branches, git graph, files, terminal commands) to the host it belongs to
- Split or close terminal panes from the terminal's right-click menu

## [0.1.33]

- Expand any file in the Git graph's commit details to read its diff inline, and Ctrl/Cmd-click a second commit to compare the two
- Right-click commits, uncommitted changes, and branch, remote, or tag labels in the Git graph to check out, create branches and tags, cherry-pick, revert, merge, rebase, reset, stash, discard, push, rename, or delete; anything destructive asks first, and Shift+F10 opens the menu from the keyboard
- Report mouse clicks and scrolling to terminal apps that ask for them, support the kitty keyboard protocol and focus reports, answer color queries with the theme's real colors, and flag terminal panels that need attention when an agent there asks for it

## [0.1.32]

- Keep the bottom panel's terminal buttons on one row instead of letting them stack and overflow, and light up the documented split, resize, and close shortcuts there on Windows, including Windows Terminal's Shift+Alt+=, Shift+Alt+-, and Shift+Alt+arrow chords
- Recognize inline code file paths in the transcript as links that open the file in the Files panel

## [0.1.31]

- Keep workspace panels (Files, Git, and both terminals) across sessions tied to the workspace directory, and reorder header toggle buttons to lead with the bottom terminal

## [0.1.30]

- Turn coding agents on or off separately for this computer and for each connected WSL or SSH host. Every agent has a switch, including ones not detected yet, and later scans skip agents you turn off

## [0.1.29]

- Browse the project's commit history in a Git graph tab in the right panel, with branch lanes, branch and tag labels, search, and a detail view of each commit's message and files
- Resize the right panel and bottom panel as far as the window allows instead of stopping at a fixed size

## [0.1.28]

- Scroll full-screen terminal apps such as Claude Code with the mouse wheel; Shift-scroll still moves the terminal's own history
- Offer the reasoning effort picker for Grok 4.7 and Grok 4.7 Fast in Grok Build, including Extra High

## [0.1.27]

- Split the bottom panel terminal into panes with keyboard shortcuts, so one session can watch two shells or logs side by side
- Draw mermaid fences as rendered diagrams in the transcript markdown, with a refined block rhythm for headings, lists, and code

## [0.1.26]

- Paste images and copied files straight into the terminal: a clipboard image is saved to a file and its path is typed into the shell (BMP and TIFF screenshots are re-encoded as PNG first), and copied files paste as shell-quoted paths — remote terminals upload images to the daemon host and say what they had to skip
- Show context compaction in the transcript as its own row with an archive glyph and state ("Compacting context", "Compacted context", failures) for Claude and OpenCode, instead of hiding it among tool calls, and cap collapsed activity summaries at the two most important kinds with the rest folded into a count
- Add a Check for Updates command to the palette, an install button and check action in Settings → General, a toast when an update is ready, and native silent updates on Windows through the installer handoff
- Read ACP tool output as text instead of escaped JSON envelopes, and size markdown table columns so code paths never wrap mid-path

## [0.1.25]

- Fix Chinese and other IME text input in the terminal, including composition previews, candidate window positioning, confirmation, and cancellation while preserving terminal control keys

## [0.1.24]

- Stream file downloads from the right panel in chunks instead of one whole-file message: no size cap remains, downloads show a live card with progress and a cancel button in the notification area, and canceled or failed transfers remove their partial file — all unchanged over WSL and SSH bridges
- Scope bottom panel terminal tabs to each session: switching tasks parks their terminals with the processes alive and restores them on return, instead of one window-global list

## [0.1.23]

- Lead activity groups with reasoning, stream thoughts inline, and fold intermediate tool noise during active turns
- Render plan steps as structured checklists with progress indicators in transcript activity cards
- Collapse long user messages into compact previews with a "Show more" / "Show less" disclosure
- Support multi-select option checklists in structured user input requests
- Preserve tool arguments and file changes across ACP tool call updates
- Show Droid autonomy level tags in the runtime mode selector

## [0.1.22]

- Serve in-app updates from this fork's own GitHub releases on every platform: the macOS, Windows, and Linux feeds and signed downloads now resolve against `gaoxiang89/waku-droid` release assets, with the Linux updater pinning enclosure URLs to that repository's downloads
- This release also carries everything listed under 0.1.21 below, which this fork never published

## [0.1.21]

- Manage files from the right panel's file list on any host: right-click a file to download it to your machine, rename files and folders inline, or delete them after a confirmation — including over WSL and SSH
- Connect to WSL distributions and SSH hosts from Settings → Connections: tasks, files, Git, checkpoints, and terminals run on that host while Waku only renders, and every package carries the static Linux daemon it installs there
- Add Factory Droid as a provider, with each model's own reasoning levels and Waku's modes mapped to Droid's autonomy levels; dk users get their managed key automatically through `droid-dk`, and a running turn keeps its thinking and tool groups expanded until the turn settles, so reasoning interleaved with answer text stays visible
- Show why model discovery failed, such as a rejected `FACTORY_API_KEY`, instead of an empty model list
- Organize the sidebar as host → workspace → session, with denser rows and status dots
- Add a terminal panel below the composer, toggled with ⌘J / Ctrl+J: run several terminals as tabs, open new ones with ⇧⌘J / Ctrl+Shift+J, switch tabs with Ctrl+PageUp/PageDown, and switch tasks without losing a running terminal
- Configure each connected host's provider binaries from its own tab on the Providers page
- Show the app version and every connected daemon's version under Settings → General → About
- Fix Grok Build, Cursor, Kimi, and Fx failing to start on Windows, and end the agent process when its session closes

## [0.1.20]

- Support the OpenCode 2.0 release, which now installs as `opencode`: OpenCode runs on its shared background service, OpenCode 2 beta and OpenCode 1 tasks continue as OpenCode tasks, and OpenCode's free models work in Waku tasks
- Fix rewinding or branching an OpenCode task after steering it mid-turn, which forked OpenCode's conversation at the wrong turn
- Fix OpenCode tasks going silent when the OpenCode service restarts; a turn it interrupted now continues in place once the service is back
- Fix Cursor model discovery and options so the pickers list every model the Cursor CLI advertises, with its reasoning effort, fast mode, and context window
- Show the release version in Claude model names, such as Opus 4.6 (1M context), in the model picker and composer
- Make the project picker searchable and scrollable, keeping long project lists reachable with the new-project and no-project actions pinned below
- Fix Pi sessions failing to start with "Could not initialize Pi" when Pi is slow to load extensions
- Keep long user messages compact: they scroll inside their bubble with edge fades instead of taking over the transcript

## [0.1.19]

- Render inline and block LaTeX math in Markdown, with a Copy Expression action and a setting to show the source
- Fix OpenCode 2 context usage to reflect the latest request instead of cumulative session totals, and cap the meter at 100%
- Clear model search when selecting a provider or Favorites tab
- Make loading spinners smoother with animations at up to 60 FPS

## [0.1.18]

- Fix Codex session forking
- Add OpenCode 2 support, add reasoning effort option for both OpenCode and OpenCode 2
- Fix memory usage for long-running sessions

## [0.1.17]

- Fix the OpenCode Resume list showing only sessions started outside a git checkout; it now lists sessions from every project
- Hold Claude's turn open while it waits on background work

## [0.1.16]

- Import and continue conversations started in agent CLIs with `/resume` or the command palette across every provider, in both Waku and Waku Web
- Linux: add signed in-app updates with clean relaunch and automatic rollback
- Copy Waku task IDs and agent CLI thread IDs from task info or the command palette
- Keep each response's actions and changed-file summary after its final tool activity
- Keep the selected task visible when navigating the sidebar
- Let nested transcript and command-output scrollers hand wheel gestures to the page only at their boundaries
- Keep multiline background-work titles on one line in summaries and panel headers

## [0.1.15]

- Codex thread goals: type /goal to set a persistent objective the task keeps pursuing — before or after the first message — with its autonomous pursuit streaming into the transcript, a status chip showing live budget or elapsed time, and a dialog to edit, pause, resume, or clear the goal (also in Waku Web)
- Discover provider-native slash commands and skills from installed agent CLIs, including multiline YAML descriptions
- Add reasoning effort selection for Grok
- Reconnect remote daemon sessions automatically after connection interruptions
- Fix Command/Ctrl+Enter steering after a provider response starts streaming
- Fix transcript file links on Windows
- Fix OpenCode dropping the first streamed event and hanging during cancellation on Windows

## [0.1.14]

- Group sidebar tasks by project or update date, order them newest or oldest first, and collapse sections
- Find in page: Search the full transcript by keywords using cmd-f or ctrl-f
- Switch between recent tasks with Ctrl+Tab and Ctrl+Shift+Tab
- Carry the current access mode into new tasks and remember it between launches
- Fix OpenCode access-mode permissions and restore pending permission prompts when resuming sessions
- Show Codex file reads, listings, and searches as file activity instead of raw commands
- Keep long panel and background-work titles on one truncated line
- Increase the minimum UI text size for better legibility

## [0.1.13]

- Add Vercel Fx support
- Support DeepSeek Harness 0.1.1 without opening its web UI
- Collapse earlier activity groups when a running turn moves on to newer transcript output

## [0.1.12]

- Invoke Codex, Pi, and Oh My Pi skills with their native syntax
- Stream live output from Claude background tasks
- Steer the oldest queued follow-up with Command/Ctrl+Enter in an empty composer
- Fix model and reasoning option selection for Cursor
- Fix npm-installed provider detection on Windows
- Fix daemon terminal sessions hanging during shutdown
- Exclude copied history from forked Codex sessions from usage totals
- Keep separate Codex reasoning sections on separate lines

## [0.1.11]

- Highlight Markdown in the file editor, and toggle between source and a rendered preview
- Add UI and code font size settings
- macOS: Add "Open in.." button to open project folder in selected application

## [0.1.10]

- Add Kimi Code support
- Add Oh My Pi support
- Fix markdown table rendering

## [0.1.8]

- Fix `PATH` resolution on Windows

## [0.1.4]

- Fix text selection in diff view

## [0.1.3]

- Pin Codex and Claude commit message generation to cheap models: gpt-5.6-luna and claude-4.5-haiku
- Animate sidebars
- Render provider file edits as inline diffs in the transcript
- Fix claude task title generation

## [0.1.2]

- Fix regression: user bubble should fit its content width

## [0.1.1]

- Give nested Markdown the full message width
- Cap composer height and scroll overflow with an overlay scrollbar
- Keep drag-selecting text past the input bounds
- Fix char boundary panic when sliding the live reasoning window

## [0.1.0]

- Add standalone Waku daemon and browser client
- Add Linux support (X11 and Wayland, you need to build from source for now)
- Answer agent questions directly in the composer
- Redesign queued follow-ups as composer cards with per-message steering
- Add DeepSeek agent preset selection (Standard, Code, Minimal, and Creator)
- Add Claude context window and ultracode effort options
- Add /fast command to toggle fast mode for Codex
- Show the latest activity in live transcript headers
- Add soft wrapping and keyboard copy feedback
- Add terminal overlay scrollbar and measure cell width from the font
- Restore window position, size, and display across launches
- Contain wheel scrolling in activity and command output viewports
- Smooth streaming markdown and reduce CPU usage while streaming

## [0.0.13]

- Add DeepSeek Harness provider
- Render user message as Markdown and linkify bare URLs
- Share one resident OpenCode serve per workspace across sessions

## [0.0.12]

- Inherit the login-shell environment for provider commands
- Fix model traits across provider switches
- Keep branch change counts current and include untracked files
- Normalize SIGCHLD for provider children
- Fix Grok model discovery

## [0.0.11]

- Fix provider detection for CLIs installed through shell PATH managers such as
  nvm and fnm
- Show models registered by Pi extensions
- Fix the model picker closing when entering a space in search
- Fix duplicate transcript history when resuming ACP sessions

## [0.0.10]

- Fix crash in due to IME composition
- Fix typo

## [0.0.9]

- Add OpenCode Go support in usage popover
- Fix app icon
- Fix Cursor model detection

## [0.0.8]

- Initial release
