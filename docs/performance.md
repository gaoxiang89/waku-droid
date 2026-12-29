# Render performance

How Narel keeps CPU flat while terminals stream and large files/diffs/graphs
are on screen, and how to measure before changing any of it.

The one-line model: **CPU ≈ redraw rate × visible element count.** GPUI
rebuilds and lays out every visible element on every frame a view renders, so
every rule below either bounds how often frames happen or how much is visible
inside one.

## Who is allowed to cause a frame

A frame happens when an entity is notified, when `window.refresh()` is called,
or when something re-arms `request_animation_frame`.

- `cx.notify(view)` re-renders that view and its ancestors; cached sibling
  panes replay.
- `window.refresh()` re-renders everything and bypasses every cached pane.
  Reserve it for genuine whole-window invalidation: theme, drags, hovers that
  cross panes.
- `request_animation_frame` is display-rate for as long as it re-arms. Never
  arm it for decorative motion; check `cx.reduce_motion()`. Panel show/hide
  slides and the pulse clock are the only sanctioned transient/frame drivers.

The root `Waku` view stays thin: the sidebar, bottom panel, right panel, and
Files panel are `WakuPane` islands embedded with `Entity::cached`. Each pane
observes the root so cached content can never show stale state. While
`panels_sliding()` is true the observer skips the fan-out; the sliding panel
misses its cache from its moving extent and rebuilds, while static islands
replay. A cached pane lays out its content as a root, so a `flex_1` subtree
needs a `size_full` wrapper.

## Cadences

- Terminal output is coalesced before it notifies the view; a burst of PTY
  output must not turn into one frame per chunk. The terminal marks damage and
  schedules its own repaint; treat terminal streaming as a redraw source that
  must stay bounded, not as a reason for root-level notifies.
- Repeating animation rides the shared self-parking clock in
  [src/ui/motion.rs](../src/ui/motion.rs): loaders read a phase from a shared
  epoch, leases expire 300 ms after the last paint, and the clock parks when no
  leases remain. Never use `with_animation(...).repeat()`.
- Overlay scrollbars schedule a single one-shot wake for hold expiry and ride
  the pulse clock only through the fade in
  [src/ui/scrollbar.rs](../src/ui/scrollbar.rs). A scrollable surface that is
  updated continuously must not repaint at pulse rate merely to hold the bar
  visible.

## No I/O in frames

Rendering owns the UI thread and runs for every visible item every frame:

- Never spawn subprocesses, walk directories, query Git, read files, hit the
  network, or take blocking locks from `render`, row builders, or measurement
  paths. That includes cached-after-first-hit work: the first hit still stalls.
- Start the work on `cx.background_executor().spawn` or a query cache, then
  `cx.notify()` when it lands. Render reads only stored state and degrades
  gracefully on a miss ("not known yet").
- Resolve a whole workspace/catalog in one background pass, guarded by a
  generation or query token so a superseded result cannot overwrite newer
  state (`QueryCache`, `RefreshQueue` in [src/query.rs](../src/query.rs)).
- One-shot user actions may work synchronously when freshness beats latency;
  frames may not.

## Bounding what is visible

- Long collections use `list()`: the Git graph, working-tree diff, branch
  picker, and diff tree are virtualized; row builders must not rebuild
  whole-collection state. Hoist that to a cache refreshed once per frame or on
  change.
- Cache derived row data by fingerprint or query key (diff text/syntax
  tokenization, Git graph rows, file tree entries), hashing at display
  granularity so continuous updates do not bust the cache every frame.
- Keep per-frame allocations proportional to visible rows. Avoid cloning
  whole snapshots in `render`; store `Arc` snapshots and read them.
- Diff and file previews cap rendered lines (see `MAX_RENDERED_DIFF_LINES`)
  while preserving the full file summary in the tree.

## Markdown math

Inline `$…$` and display `$$…$$` formulas use the native RaTeX engine
([src/md/math.rs](../src/md/math.rs)). Parsing TeX, loading embedded font
outlines, producing SVGs and rasterizing them all run on the background
executor. A frame only queues cache misses and reads completed results.
The General setting **Render math expressions** is enabled by default.
