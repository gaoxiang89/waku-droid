#!/usr/bin/env bun

import { $ } from "bun";
import { humanBytes, pruneIncrementalSessions } from "./clean-cache";
import { bundleComputerUse } from "./cua-driver";
import { watch, type FSWatcher } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "..");
const isMacOS = process.platform === "darwin";
const isWindows = process.platform === "win32";
const appName = "Narel Debug";
const targetDir = resolve(root, process.env.CARGO_TARGET_DIR || "target");
const executableSuffix = isWindows ? ".exe" : "";
const appPath = isMacOS
  ? join(targetDir, "debug/Narel Debug.app")
  : join(targetDir, `debug/narel${executableSuffix}`);
const daemonPath = join(
  targetDir,
  `debug/narel-debug-daemon${executableSuffix}`,
);
const watchedDirectories = [
  "src",
  "crates",
  "assets",
  "resources",
  "locales",
  "scripts",
];
const watchedFiles = ["Cargo.toml", "Cargo.lock", "build.rs"];
const rebuildDebounceMs = 1_000;
type BuildTarget = "app" | "daemon";
type HyprlandWorkspace = {
  id: number;
  name: string;
  selector: string;
};
type HyprlandContext = {
  workspace: HyprlandWorkspace;
  anchorSelector?: string;
};

$.cwd(root);

let app: ReturnType<typeof Bun.spawn> | undefined;
let stopping = false;
let building = false;
let queuedBuild: BuildTarget | undefined;
let debouncedBuild: BuildTarget | undefined;
let appChangeRevision = 0;
let daemonChangeRevision = 0;
let rebuildTimer: ReturnType<typeof setTimeout> | undefined;
const watchers: FSWatcher[] = [];
const hyprlandRuleKeys = [
  "waku_dev_workspace_rule",
  "waku_dev_background_rule",
] as const;
const hyprlandSubscriptionKey = "waku_dev_window_open_subscription";
const hyprlandLaunchArmedKey = "waku_dev_launch_armed";
const hyprlandOwnerKey = "waku_dev_owner";
let hyprlandRulesInstalled = false;
let hyprlandWarningShown = false;

function luaString(value: string): string {
  const bytes = new TextEncoder().encode(value);
  const escaped = Array.from(
    bytes,
    (byte) => `\\${byte.toString().padStart(3, "0")}`,
  ).join("");
  return `"${escaped}"`;
}

async function activeHyprlandContext(): Promise<HyprlandContext | undefined> {
  if (
    process.platform !== "linux" ||
    process.env.HYPRLAND_INSTANCE_SIGNATURE === undefined
  ) {
    return undefined;
  }

  const [workspaceResult, windowResult] = await Promise.all([
    $`hyprctl -j activeworkspace`.quiet().nothrow(),
    $`hyprctl -j activewindow`.quiet().nothrow(),
  ]);
  if (workspaceResult.exitCode !== 0) return undefined;

  try {
    const workspace = JSON.parse(workspaceResult.stdout.toString()) as {
      id?: unknown;
      name?: unknown;
    };
    if (
      typeof workspace.id !== "number" ||
      !Number.isInteger(workspace.id) ||
      typeof workspace.name !== "string" ||
      workspace.name.length === 0
    ) {
      return undefined;
    }
    const context: HyprlandContext = {
      workspace: {
        id: workspace.id,
        name: workspace.name,
        selector:
          workspace.id > 0 ? workspace.id.toString() : `name:${workspace.name}`,
      },
    };

    if (windowResult.exitCode === 0) {
      try {
        const window = JSON.parse(windowResult.stdout.toString()) as {
          stableId?: unknown;
          workspace?: { id?: unknown; name?: unknown };
        };
        if (
          typeof window.stableId === "string" &&
          /^[0-9a-f]+$/i.test(window.stableId) &&
          window.workspace?.id === workspace.id &&
          window.workspace.name === workspace.name
        ) {
          context.anchorSelector = `stableid:${window.stableId.toLowerCase()}`;
        }
      } catch {
        // The workspace rule still works when there is no usable anchor.
      }
    }

    return context;
  } catch {
    return undefined;
  }
}

// Hyprland normally maps a new window onto whichever workspace is active and,
// in the scrolling layout, inserts it after the focused window. Remember the
// watcher terminal as well as its workspace so background rebuilds can retain
// both the destination and the neighboring column.
const hyprlandContext = await activeHyprlandContext();

async function prepareHyprlandLaunch(): Promise<void> {
  if (hyprlandContext === undefined) return;

  const { workspace: hyprlandWorkspace, anchorSelector } = hyprlandContext;
  const [workspaceRuleKey, backgroundRuleKey] = hyprlandRuleKeys;
  const isAnotherWorkspaceActive =
    hyprlandWorkspace.id > 0
      ? `active == nil or active.id ~= ${hyprlandWorkspace.id}`
      : `active == nil or active.name ~= ${luaString(hyprlandWorkspace.name)}`;
  const code = `
    local workspace_key = ${luaString(workspaceRuleKey)}
    local background_key = ${luaString(backgroundRuleKey)}
    local subscription_key = ${luaString(hyprlandSubscriptionKey)}
    local armed_key = ${luaString(hyprlandLaunchArmedKey)}
    local owner_key = ${luaString(hyprlandOwnerKey)}
    local owner = ${process.pid}

    if _G[owner_key] ~= owner then
      if _G[workspace_key] ~= nil then
        _G[workspace_key]:set_enabled(false)
      end
      if _G[background_key] ~= nil then
        _G[background_key]:set_enabled(false)
      end
      if _G[subscription_key] ~= nil then
        _G[subscription_key]:remove()
      end
      _G[workspace_key] = nil
      _G[background_key] = nil
      _G[subscription_key] = nil
      _G[owner_key] = owner
    end

    if _G[workspace_key] == nil then
      _G[workspace_key] = hl.window_rule({
        name = "narel-dev-workspace",
        match = { initial_class = "sh[.]narel[.]dev" },
        workspace = ${luaString(`${hyprlandWorkspace.selector} silent`)},
      })
    end
    if _G[background_key] == nil then
      _G[background_key] = hl.window_rule({
        name = "narel-dev-background",
        match = { initial_class = "sh[.]narel[.]dev" },
        no_initial_focus = true,
        suppress_event = "activate activatefocus",
      })
    end
    ${
      anchorSelector === undefined
        ? ""
        : `
    if _G[subscription_key] == nil then
      local anchor_selector = ${luaString(anchorSelector)}
      _G[subscription_key] = hl.on("window.open", function(window)
        if not _G[armed_key] or window.initial_class ~= "sh.narel.dev" then
          return
        end
        _G[armed_key] = false

        local anchor = hl.get_window(anchor_selector)
        if anchor == nil or anchor.workspace == nil or window.workspace ~= anchor.workspace then
          return
        end

        local anchor_layout = anchor.layout
        local window_layout = window.layout
        if anchor_layout == nil or window_layout == nil or
            anchor_layout.name ~= "scrolling" or window_layout.name ~= "scrolling" or
            anchor_layout.column == nil or window_layout.column == nil then
          return
        end

        local desired_index = anchor_layout.column.index + 1
        local current_index = window_layout.column.index
        if current_index <= desired_index or #window_layout.column.windows ~= 1 then
          return
        end

        -- Swapping with each preceding singleton column rotates Waku into the
        -- desired slot while preserving the order of all intervening columns.
        -- A stacked or custom-width column cannot be rotated through this API
        -- without changing its membership or sizing, so leave it untouched.
        local columns = {}
        for _, candidate in ipairs(hl.get_workspace_windows(anchor.workspace)) do
          local layout = candidate.layout
          local column = layout ~= nil and layout.name == "scrolling" and layout.column or nil
          if column ~= nil and column.index >= desired_index and column.index < current_index then
            if #column.windows ~= 1 or math.abs(column.width - window_layout.column.width) > 0.0001 then
              return
            end
            columns[column.index] = column.windows[1]
          end
        end
        for index = desired_index, current_index - 1 do
          if columns[index] == nil then
            return
          end
        end

        -- Hyprland's swap action warps the pointer to its source window. Hold
        -- mouse focus steady and restore the exact pointer position afterward.
        local cursor = hl.get_cursor_pos()
        local follow_mouse = hl.get_config("input.follow_mouse")
        if cursor == nil or type(follow_mouse) ~= "number" then
          return
        end

        hl.config({ input = { follow_mouse = 0 } })
        pcall(function()
          for index = current_index - 1, desired_index, -1 do
            hl.dispatch(hl.dsp.window.swap({ window = window, target = columns[index] }))
          end
        end)
        hl.dispatch(hl.dsp.cursor.move({ x = cursor.x, y = cursor.y }))
        hl.config({ input = { follow_mouse = follow_mouse } })
      end)
    end
    `
    }
    local active = hl.get_active_workspace()
    _G[background_key]:set_enabled(${isAnotherWorkspaceActive})
    _G[armed_key] = true
  `;
  const result = await $`hyprctl eval ${code}`.quiet().nothrow();
  if (result.exitCode !== 0) {
    if (!hyprlandWarningShown) {
      const detail =
        result.stderr.toString().trim() || result.stdout.toString().trim();
      console.warn(
        `[waku-dev] Could not pin Waku to its Hyprland workspace${detail ? `: ${detail}` : "."}`,
      );
      hyprlandWarningShown = true;
    }
    return;
  }

  if (!hyprlandRulesInstalled) {
    console.log(
      `[waku-dev] Keeping Waku beside the watcher on Hyprland workspace ${hyprlandWorkspace.name}.`,
    );
  }
  hyprlandRulesInstalled = true;
}

async function releaseHyprlandRules(): Promise<void> {
  if (!hyprlandRulesInstalled) return;
  hyprlandRulesInstalled = false;
  const code = `
    local owner_key = ${luaString(hyprlandOwnerKey)}
    if _G[owner_key] == ${process.pid} then
      for _, key in ipairs({ ${hyprlandRuleKeys.map(luaString).join(", ")} }) do
        if _G[key] ~= nil then
          _G[key]:set_enabled(false)
          _G[key] = nil
        end
      end
      local subscription_key = ${luaString(hyprlandSubscriptionKey)}
      if _G[subscription_key] ~= nil then
        _G[subscription_key]:remove()
        _G[subscription_key] = nil
      end
      _G[${luaString(hyprlandLaunchArmedKey)}] = false
      _G[owner_key] = nil
    end
  `;
  await $`hyprctl eval ${code}`.quiet().nothrow();
}

async function build(target: BuildTarget): Promise<boolean> {
  if (target === "daemon") {
    return buildDaemon();
  }

  console.log(`[waku-dev] Building ${isMacOS ? "app bundle" : "app"}...`);
  if (!(await buildDaemon())) {
    console.error(
      "[waku-dev] Daemon build failed; keeping the current app open.",
    );
    return false;
  }
  const includeComputerUse = process.env.WAKU_BUNDLE_COMPUTER_USE === "1";
  const result = isMacOS
    ? await $`${join(root, "scripts/bundle.sh")} debug`.nothrow()
    : includeComputerUse
      ? await $`cargo build --package waku --bin narel --bin narel_js_repl --package waku-computer-use --bin narel_computer_use`.nothrow()
      : await $`cargo build --package waku --bin narel`.nothrow();
  if (result.exitCode !== 0) {
    console.error("[waku-dev] Build failed; keeping the current app open.");
    return false;
  }
  if (!isMacOS && includeComputerUse) {
    try {
      await bundleComputerUse(
        join(targetDir, "debug"),
        join(targetDir, "debug", "resources"),
        "debug",
      );
    } catch (error) {
      console.error("[waku-dev] Computer Use SDK packaging failed:", error);
      return false;
    }
  }
  return true;
}

async function buildDaemon(): Promise<boolean> {
  console.log("[narel-dev] Building daemon...");
  const result =
    await $`cargo build --package waku-daemon --features dev-binary --bin narel-debug-daemon`.nothrow();
  if (result.exitCode !== 0) {
    console.error(
      "[waku-dev] Daemon build failed; keeping the current daemon running.",
    );
    return false;
  }
  scheduleWslDaemonBuild();
  return true;
}

// WSL connections install a Linux daemon, which a Windows cargo cannot
// produce. Build it inside WSL into target/remote-dev, where debug builds look
// for it. The build targets musl first, like release packages, so the same
// daemon also runs on SSH hosts whose glibc is older than the WSL
// distribution's; without a musl toolchain it falls back to a glibc-linked
// binary, which WSL itself still runs. This runs beside the watcher so a slow
// or missing WSL never holds up a relaunch.
let wslDaemonBuild: Promise<void> | undefined;
let wslDaemonBuildQueued = false;
let wslDaemonWarningShown = false;
let wslDaemonGlibcWarningShown = false;

function scheduleWslDaemonBuild(): void {
  if (!isWindows || process.env.WAKU_DEV_SKIP_WSL_DAEMON === "1") return;
  if (wslDaemonBuild !== undefined) {
    wslDaemonBuildQueued = true;
    return;
  }
  wslDaemonBuild = buildWslDaemon().finally(() => {
    wslDaemonBuild = undefined;
    if (wslDaemonBuildQueued && !stopping) {
      wslDaemonBuildQueued = false;
      scheduleWslDaemonBuild();
    }
  });
}

async function buildWslDaemon(): Promise<void> {
  // $1 is the checkout and $2 the output directory, both as Windows paths.
  // Kept on one line so it survives the Windows command line intact.
  // Cargo builds into the distribution's own filesystem because building
  // under /mnt/c is several times slower, and the copy is renamed into place
  // so a connection in progress never reads a half-written binary.
  const script = [
    "set -e",
    '[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"',
    'command -v cargo >/dev/null || { echo "cargo is not installed in this WSL distribution" >&2; exit 127; }',
    'source_dir=$(wslpath -u "$1")',
    'output_dir=$(wslpath -u "$2")',
    'export CARGO_TARGET_DIR="$HOME/.cache/narel-target"',
    'cd "$source_dir"',
    'triple="$(uname -m)-unknown-linux-musl"',
    'output="$output_dir/narel-daemon-linux-$(uname -m)"',
    'command -v rustup >/dev/null && rustup target add "$triple" >/dev/null 2>&1 || true',
    'if cargo build --package waku-daemon --bin narel-daemon --target "$triple" 2>/tmp/narel-dev-musl.log; then built="$CARGO_TARGET_DIR/$triple/debug/narel-daemon"; mkdir -p "$output_dir"; cp "$built" "$output.tmp.$$"; mv -f "$output.tmp.$$" "$output"; echo musl',
    'else echo "musl build failed; tail of /tmp/narel-dev-musl.log follows" >&2',
    "tail -n 15 /tmp/narel-dev-musl.log >&2 || true",
    'host_musl_debug="$source_dir/target/$triple/debug/narel-daemon"',
    'host_musl_release="$source_dir/target/$triple/release/narel-daemon"',
    'if { [ -f "$host_musl_debug" ] && [ -s "$host_musl_debug" ]; } || { [ -f "$host_musl_release" ] && [ -s "$host_musl_release" ]; }; then rm -f "$output"; echo "host-musl:$triple"',
    'else cargo build --package waku-daemon --bin narel-daemon',
    'built="$CARGO_TARGET_DIR/debug/narel-daemon"',
    'mkdir -p "$output_dir"',
    'cp "$built" "$output.tmp.$$"',
    'mv -f "$output.tmp.$$" "$output"',
    "echo gnu",
    "fi",
    "fi",
  ].join("; ");
  const distro = process.env.WAKU_DEV_WSL_DISTRO;
  const distroArguments = distro ? ["--distribution", distro] : [];
  const outputDirectory = join(targetDir, "remote-dev");
  console.log("[waku-dev] Building the WSL daemon...");
  const result =
    await $`wsl.exe ${distroArguments} --exec /bin/sh -c ${script} waku-dev ${root} ${outputDirectory}`
      .quiet()
      .nothrow();
  if (result.exitCode === 0) {
    const flavor =
      result.stdout.toString().trim().split(/\r?\n/).pop()?.trim() ?? "";
    if (flavor.startsWith("host-musl:")) {
      const triple = flavor.slice("host-musl:".length);
      console.log(
        `[waku-dev] WSL musl build failed; removed any stale ${outputDirectory} daemon so deploy.rs will use the existing musl binary under target/${triple} instead of shadowing it with an older-glibc-incompatible gnu binary.`,
      );
      return;
    }
    console.log(`[waku-dev] WSL daemon ready in ${outputDirectory}.`);
    if (flavor === "gnu" && !wslDaemonGlibcWarningShown) {
      wslDaemonGlibcWarningShown = true;
      console.warn(
        "[waku-dev] The WSL daemon fell back to a glibc-linked build; it will " +
          "not run on SSH hosts with an older glibc. Install the musl toolchain " +
          "in the WSL distribution (e.g. `sudo apt-get install musl-tools`) to " +
          "build the static daemon releases carry.",
      );
    }
    return;
  }
  // A machine without WSL fails on every rebuild; say so once.
  if (wslDaemonWarningShown) return;
  wslDaemonWarningShown = true;
  const lines = `${result.stderr}\n${result.stdout}`
    .replaceAll("\0", "")
    .trim()
    .split("\n");
  console.warn(
    `[waku-dev] Could not build the WSL daemon, so WSL connections will fail. ` +
      `Set WAKU_DEV_SKIP_WSL_DAEMON=1 to stop trying.\n${lines.slice(-15).join("\n")}`,
  );
}
async function stopApp(): Promise<void> {
  const waiter = app;
  app = undefined;
  if (isMacOS) {
    await $`pkill -TERM -x ${appName}`.quiet().nothrow();
  } else if (waiter?.exitCode === null) {
    waiter.kill("SIGTERM");
  }
  if (waiter?.exitCode === null) {
    await waiter.exited;
  }
}

function launchApp(): ReturnType<typeof Bun.spawn> {
  console.log(`[waku-dev] Launching ${appPath}`);
  const command = isMacOS ? ["open", "-n", "-W", appPath] : [appPath];
  const launchedApp = Bun.spawn(command, {
    cwd: root,
    env: { ...process.env, WAKU_DAEMON_PATH: daemonPath },
    stdout: "inherit",
    stderr: "inherit",
  });
  void launchedApp.exited.then(async (exitCode) => {
    if (stopping || app !== launchedApp) return;
    app = undefined;
    stopping = true;
    closeWatchers();
    clearRebuildTimer();
    await releaseHyprlandRules();
    console.log("[waku-dev] App exited; stopping the watcher.");
    process.exitCode = exitCode;
  });
  return launchedApp;
}

function clearRebuildTimer(): void {
  if (rebuildTimer === undefined) return;
  clearTimeout(rebuildTimer);
  rebuildTimer = undefined;
}

function closeWatchers(): void {
  for (const watcher of watchers.splice(0)) watcher.close();
}

function reportWatcherError(error: Error): void {
  console.error("[waku-dev] File watcher failed:", error);
  process.exitCode = 1;
  void cleanup();
}

function mergedTarget(
  current: BuildTarget | undefined,
  next: BuildTarget,
): BuildTarget {
  return current === "app" || next === "app" ? "app" : "daemon";
}

function targetForChange(
  directory: string,
  filename: string | Buffer | null,
): BuildTarget {
  if (directory !== "crates" || filename === null) return "app";
  const relativePath = filename.toString().replaceAll("\\", "/");
  if (
    relativePath.startsWith("waku-daemon/") ||
    relativePath.startsWith("waku-core/")
  ) {
    return "daemon";
  }
  return "app";
}

function scheduleBuild(target: BuildTarget): void {
  if (stopping) return;
  daemonChangeRevision += 1;
  if (target === "app") appChangeRevision += 1;
  debouncedBuild = mergedTarget(debouncedBuild, target);
  clearRebuildTimer();
  rebuildTimer = setTimeout(() => {
    rebuildTimer = undefined;
    if (debouncedBuild !== undefined) {
      queuedBuild = mergedTarget(queuedBuild, debouncedBuild);
      debouncedBuild = undefined;
    }
    void drainBuildQueue();
  }, rebuildDebounceMs);
}

function startWatchers(): void {
  for (const directory of watchedDirectories) {
    const watcher = watch(
      join(root, directory),
      { recursive: true },
      (_eventType, filename) =>
        scheduleBuild(targetForChange(directory, filename)),
    );
    watcher.on("error", reportWatcherError);
    watchers.push(watcher);
  }

  const rootWatcher = watch(root, (_eventType, filename) => {
    if (filename && watchedFiles.includes(filename.toString()))
      scheduleBuild("app");
  });
  rootWatcher.on("error", reportWatcherError);
  watchers.push(rootWatcher);
}

// Incremental compilation is on for the workspace crates only. rustc keeps
// several sessions per crate, so after each build drop everything older than
// the newest two; those are what the next build reuses, and this is what keeps
// target/debug/incremental bounded instead of growing for the life of the
// checkout.
async function pruneIncrementalCaches(): Promise<void> {
  try {
    const pruned = await pruneIncrementalSessions({ keep: 2 });
    if (pruned.removed.length > 0) {
      console.log(
        `[waku-dev] Pruned ${pruned.removed.length} stale incremental session(s) (${humanBytes(pruned.bytes)}).`,
      );
    }
  } catch (error) {
    console.warn("[waku-dev] Could not prune incremental caches:", error);
  }
}

async function drainBuildQueue(): Promise<void> {
  if (building || stopping) return;
  building = true;
  try {
    while (queuedBuild !== undefined && !stopping) {
      const target = queuedBuild;
      queuedBuild = undefined;
      const buildAppRevision = appChangeRevision;
      const buildDaemonRevision = daemonChangeRevision;
      // Windows refuses to replace a running executable, so the app has to
      // close before cargo can relink it. A failed link leaves the previous
      // binary in place, so it can come back up below.
      if (isWindows && target === "app") await stopApp();
      if (!(await build(target)) || stopping) {
        if (isWindows && target === "app" && !stopping && app === undefined) {
          console.log("[waku-dev] Relaunching the previous binary.");
          app = launchApp();
        }
        continue;
      }

      await pruneIncrementalCaches();

      if (target === "daemon") {
        if (daemonChangeRevision === buildDaemonRevision) {
          console.log(
            "[waku-dev] Daemon rebuilt; Waku will swap the process without relaunching.",
          );
        }
        continue;
      }

      // App changes make a bundle compiled from an older revision stale. A
      // daemon-only edit does not: launch the app, then let its supervisor pick
      // up the independently rebuilt daemon.
      if (appChangeRevision !== buildAppRevision) {
        console.log(
          "[waku-dev] More changes arrived during the build; waiting to rebuild.",
        );
        continue;
      }

      await stopApp();
      if (!stopping) await prepareHyprlandLaunch();
      if (!stopping) app = launchApp();
    }
  } finally {
    building = false;
    if (queuedBuild !== undefined && !stopping) void drainBuildQueue();
  }
}

async function cleanup(): Promise<void> {
  if (stopping) return;
  stopping = true;
  console.log("[waku-dev] Stopping watcher and app...");
  closeWatchers();
  clearRebuildTimer();
  await stopApp();
  await releaseHyprlandRules();
}

process.on("SIGINT", () => void cleanup());
process.on("SIGTERM", () => void cleanup());

await pruneIncrementalCaches();
startWatchers();
building = true;
const initialAppRevision = appChangeRevision;
const initialBuildSucceeded = await build("app");
building = false;
if (initialBuildSucceeded && appChangeRevision === initialAppRevision) {
  await stopApp();
  await prepareHyprlandLaunch();
  if (!stopping) app = launchApp();
} else if (initialBuildSucceeded) {
  console.log(
    "[waku-dev] Changes arrived during the initial build; waiting to rebuild.",
  );
  if (queuedBuild !== undefined) void drainBuildQueue();
} else {
  // A work-in-progress tree that does not compile still deserves a watcher:
  // exiting here would force a manual restart after the first fix. Watchers
  // are already running, so the next edit retries the build.
  console.log(
    "[waku-dev] Initial build failed; the watcher is waiting. " +
      "Fix the errors and save to build and launch Waku.",
  );
}

console.log(
  "[waku-dev] Watching for source changes. Daemon-only edits hot-reload without relaunching Waku.",
);
