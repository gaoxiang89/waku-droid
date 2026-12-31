// Microsoft's out-of-band ConPTY (the same sidecar Zed and Alacritty ship).
// The inbox Windows ConPTY consumes the child's mouse-tracking DECSET modes
// (?1000/?1002/?1003/?1006) instead of forwarding them, so the terminal
// emulator never learns that a full-screen TUI asked for mouse reporting.
// Keeping conpty.dll + OpenConsole.exe next to narel-daemon.exe lets
// portable-pty load the newer implementation, which forwards those modes.
import { $ } from "bun";
import { existsSync } from "node:fs";
import { copyFile, mkdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";

const conptyVersion = "1.24.10621.0";
const conptyUrl =
  "https://github.com/microsoft/terminal/releases/download/v1.24.10621.0/Microsoft.Windows.Console.ConPTY.1.24.260303001.nupkg";
const conptyFiles = ["conpty.dll", "OpenConsole.exe"] as const;

function hostArchitecture(): "x64" | "arm64" | undefined {
  if (process.arch === "x64") return "x64";
  if (process.arch === "arm64") return "arm64";
  return undefined;
}

async function filesMatch(left: string, right: string): Promise<boolean> {
  try {
    const [leftStats, rightStats] = await Promise.all([stat(left), stat(right)]);
    if (leftStats.size !== rightStats.size) return false;
    const [leftBytes, rightBytes] = await Promise.all([
      readFile(left),
      readFile(right),
    ]);
    return leftBytes.equals(rightBytes);
  } catch {
    return false;
  }
}

async function stageCachedFiles(cacheDirectory: string): Promise<string[]> {
  const cached = conptyFiles.map((name) => join(cacheDirectory, name));
  if (cached.every((file) => existsSync(file))) return cached;

  const architecture = hostArchitecture();
  if (!architecture) {
    throw new Error(`unsupported Windows architecture: ${process.arch}`);
  }

  await mkdir(cacheDirectory, { recursive: true });
  const archive = join(cacheDirectory, "conpty.nupkg.zip");
  const extracted = join(cacheDirectory, "extract");
  console.log(
    `[narel] Downloading Windows Console ConPTY ${conptyVersion}...`,
  );
  const response = await fetch(conptyUrl);
  if (!response.ok) {
    throw new Error(`download failed with HTTP ${response.status}`);
  }
  await writeFile(archive, Buffer.from(await response.arrayBuffer()));
  await rm(extracted, { recursive: true, force: true });
  await mkdir(extracted, { recursive: true });
  const expandArchive = `Expand-Archive -LiteralPath '${archive.replaceAll("'", "''")}' -DestinationPath '${extracted.replaceAll("'", "''")}' -Force`;
  await $`powershell -NoProfile -NonInteractive -Command ${expandArchive}`.quiet();

  const sources =
    architecture === "x64"
      ? [
          join(extracted, "runtimes/win-x64/native/conpty.dll"),
          join(extracted, "build/native/runtimes/x64/OpenConsole.exe"),
        ]
      : [
          join(extracted, "runtimes/win-arm64/native/conpty.dll"),
          join(extracted, "build/native/runtimes/arm64/OpenConsole.exe"),
        ];
  for (let index = 0; index < conptyFiles.length; index += 1) {
    if (!existsSync(sources[index])) {
      throw new Error(`ConPTY package is missing ${sources[index]}`);
    }
    await copyFile(sources[index], cached[index]);
  }
  await rm(extracted, { recursive: true, force: true });
  await rm(archive, { force: true });
  return cached;
}

/**
 * Make sure `conpty.dll` and `OpenConsole.exe` are present in every directory
 * that runs `narel-daemon.exe` (the debug target dir for the watcher, the
 * release staging dir for packaging). Downloads once into the target cache.
 */
export async function ensureWindowsConpty(options: {
  targetDirectory: string;
  destinations: string[];
  required?: boolean;
}): Promise<boolean> {
  if (process.platform !== "win32") return true;
  const architecture = hostArchitecture();
  if (!architecture) {
    const message = `unsupported Windows architecture: ${process.arch}`;
    if (options.required) throw new Error(message);
    console.warn(`[narel] ${message}; skipping ConPTY sidecar.`);
    return false;
  }

  const cacheDirectory = join(
    options.targetDirectory,
    ".conpty",
    conptyVersion,
    architecture,
  );
  let cached: string[];
  try {
    cached = await stageCachedFiles(cacheDirectory);
  } catch (error) {
    const message = `Could not prepare Windows Console ConPTY ${conptyVersion}: ${error}`;
    if (options.required) throw new Error(message);
    console.warn(
      `[narel] ${message}; terminal mouse reporting keeps using the built-in fallback.`,
    );
    return false;
  }

  for (const destination of options.destinations) {
    await mkdir(destination, { recursive: true });
    for (let index = 0; index < conptyFiles.length; index += 1) {
      const target = join(destination, conptyFiles[index]);
      if (await filesMatch(cached[index], target)) continue;
      try {
        await copyFile(cached[index], target);
      } catch (error) {
        const message = `Could not install ${target}: ${error}`;
        if (options.required) throw new Error(message);
        console.warn(`[narel] ${message}`);
      }
    }
  }
  return true;
}
