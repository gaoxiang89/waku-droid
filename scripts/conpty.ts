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
const conptyNupkgSha256 =
  "2c57cb7da7e19fa06c86487c8d9b5c307d65695429fa15a854bf5f3cddca9e1d";
const conptyFiles = ["conpty.dll", "OpenConsole.exe"] as const;

type ConptyArchitecture = "x64" | "arm64";

function resolveArchitecture(
  architecture?: string,
): ConptyArchitecture | undefined {
  switch (architecture ?? process.arch) {
    case "x64":
    case "x86_64":
      return "x64";
    case "arm64":
    case "aarch64":
      return "arm64";
    default:
      return undefined;
  }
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

async function stageCachedFiles(
  cacheDirectory: string,
  architecture: ConptyArchitecture,
): Promise<string[]> {
  const cached = conptyFiles.map((name) => join(cacheDirectory, name));
  if (cached.every((file) => existsSync(file))) return cached;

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
  const bytes = Buffer.from(await response.arrayBuffer());
  const actualSha256 = new Bun.CryptoHasher("sha256")
    .update(bytes)
    .digest("hex");
  if (actualSha256 !== conptyNupkgSha256) {
    throw new Error(
      `SHA-256 mismatch for ConPTY ${conptyVersion}: expected ${conptyNupkgSha256}, got ${actualSha256}`,
    );
  }
  await writeFile(archive, bytes);
  await rm(extracted, { recursive: true, force: true });
  await mkdir(extracted, { recursive: true });
  // bsdtar ships with Windows 10 1803+ and extracts zip archives directly.
  // It avoids PowerShell's Expand-Archive, which can exit 0 after a
  // non-terminating extraction error and leave the cache empty.
  const tar = join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe");
  await $`${tar} -xf ${archive} -C ${extracted}`.quiet();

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
  architecture?: string;
  required?: boolean;
}): Promise<boolean> {
  if (process.platform !== "win32") return true;
  const architecture = resolveArchitecture(options.architecture);
  if (!architecture) {
    const message = `unsupported Windows architecture: ${options.architecture ?? process.arch}`;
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
    cached = await stageCachedFiles(cacheDirectory, architecture);
  } catch (error) {
    const message = `Could not prepare Windows Console ConPTY ${conptyVersion}: ${error}`;
    if (options.required) throw new Error(message);
    console.warn(
      `[narel] ${message}; terminal sessions will fall back to the inbox Windows ConPTY.`,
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
