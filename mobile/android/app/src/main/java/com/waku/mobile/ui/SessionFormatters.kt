package com.waku.mobile.ui

import uniffi.waku_mobile_core.MobileSessionSummary

data class SessionDisplayMeta(
    val primaryTitle: String,
    val processLabel: String?,
    val compactCwd: String,
)

/**
 * Cleans ugly raw executable paths (e.g. `C:\Program Files\PowerShell\7\pwsh.exe`)
 * into friendly process names (`PowerShell 7`) while preserving meaningful CLI titles
 * (e.g. `Antigravity CLI`, `Claude Code`, `Codex`).
 */
fun formatShellOrProcessTitle(rawTitle: String?, fallbackCwd: String? = null): String {
    val trimmed = rawTitle?.trim().orEmpty()
    if (trimmed.isEmpty()) {
        return fallbackCwd?.let { extractFolderName(it) }?.takeIf { it.isNotBlank() } ?: "Terminal"
    }

    val withoutAdmin = trimmed
        .removePrefix("Administrator:")
        .removePrefix("管理员:")
        .trim()

    val looksLikePath = withoutAdmin.contains('\\') ||
        (withoutAdmin.startsWith("/") && !withoutAdmin.contains(' ')) ||
        withoutAdmin.matches(Regex("^[A-Za-z]:.*"))

    if (!looksLikePath) {
        return prettifyKnownExe(withoutAdmin)
    }

    val normalized = withoutAdmin.replace('\\', '/')
    val segments = normalized.split('/').filter { it.isNotBlank() }
    val last = segments.lastOrNull().orEmpty()
    val exeLower = last.lowercase()

    if (exeLower == "pwsh.exe" || exeLower == "pwsh") {
        val major = segments.dropLast(1).lastOrNull()?.takeIf { it.all(Char::isDigit) }
        return if (major != null) "PowerShell $major" else "PowerShell"
    }

    return prettifyKnownExe(last).ifBlank { withoutAdmin }
}

private fun prettifyKnownExe(name: String): String {
    val stripped = name.removeSuffix(".exe").removeSuffix(".EXE")
    return when (stripped.lowercase()) {
        "pwsh" -> "PowerShell"
        "powershell" -> "PowerShell"
        "cmd" -> "CMD"
        "wsl" -> "WSL"
        "bash" -> "bash"
        "zsh" -> "zsh"
        "fish" -> "fish"
        "sh" -> "sh"
        "nu" -> "Nushell"
        "git-bash" -> "Git Bash"
        else -> stripped
    }
}

private val GENERIC_SHELL_NAMES = setOf(
    "powershell", "powershell 7", "powershell 5", "cmd", "wsl",
    "bash", "zsh", "fish", "sh", "nushell", "git bash", "terminal",
)

fun formatCompactPath(path: String): String {
    val trimmed = path.trim()
    if (trimmed.isEmpty()) return ""
    val normalized = trimmed.replace('\\', '/')
    val homeMatch = Regex("^(?:[A-Za-z]:)?/(?:Users|home)/[^/]+(/.*)?$").matchEntire(normalized)
    if (homeMatch != null) {
        val rest = homeMatch.groupValues[1]
        return if (rest.isEmpty()) "~" else "~$rest"
    }
    val parts = normalized.split('/').filter { it.isNotBlank() }
    return if (parts.size > 3) {
        "…/${parts.takeLast(2).joinToString("/")}"
    } else {
        normalized
    }
}

private fun extractFolderName(path: String): String {
    return path.replace('\\', '/').trimEnd('/').substringAfterLast('/').ifBlank { path }
}

fun resolveSessionDisplayMeta(session: MobileSessionSummary?): SessionDisplayMeta {
    if (session == null) {
        return SessionDisplayMeta(
            primaryTitle = "CLI Session",
            processLabel = null,
            compactCwd = "",
        )
    }

    val cleanedTitle = formatShellOrProcessTitle(session.title, session.cwdDisplay)
    val project = session.projectName?.trim()?.takeIf { it.isNotBlank() }
    val compactCwd = formatCompactPath(session.cwdDisplay)
    val isGenericShell = cleanedTitle.lowercase() in GENERIC_SHELL_NAMES

    return if (isGenericShell && project != null) {
        SessionDisplayMeta(
            primaryTitle = project,
            processLabel = cleanedTitle,
            compactCwd = compactCwd,
        )
    } else {
        SessionDisplayMeta(
            primaryTitle = cleanedTitle,
            processLabel = project?.takeIf { !it.equals(cleanedTitle, ignoreCase = true) },
            compactCwd = compactCwd,
        )
    }
}

/**
 * Extracts the last substantial non-blank block from a terminal transcript for quick copying.
 */
fun extractLastBlock(transcript: String): String {
    val lines = transcript.lines()
    var end = lines.lastIndex
    while (end >= 0 && lines[end].isBlank()) end--
    if (end < 0) return ""

    var start = end
    var seenNonPrompt = false
    while (start > 0) {
        val line = lines[start]
        val trimmed = line.trim()
        if (seenNonPrompt && (trimmed.startsWith("$ ") || trimmed.startsWith("> ") || trimmed.startsWith("❯ "))) {
            break
        }
        if (trimmed.isNotEmpty() && !trimmed.startsWith("⚡")) {
            seenNonPrompt = true
        }
        if (end - start >= 60) break
        start--
    }
    return lines.subList(start, end + 1).joinToString("\n").trim()
}
