package com.waku.mobile.data

import java.net.URI
import java.util.UUID

enum class AppThemeMode(val storageValue: String, val displayLabel: String) {
    SYSTEM("system", "System"),
    DARK("dark", "Dark"),
    LIGHT("light", "Light");

    companion object {
        fun fromStorage(value: String?): AppThemeMode =
            entries.firstOrNull { it.storageValue == value } ?: DARK
    }
}

enum class TerminalDisplayMode(val label: String, val shortLabel: String) {
    FOLLOW_DESKTOP("Follow Desktop", "Desktop"),
    MOBILE_FIT("Mobile Fit", "Fit"),
    TEXT_READER("Text Reader", "Reader"),
}

enum class TerminalInputMode(val label: String) {
    COMPOSER("Composer"),
    DIRECT_PTY("Direct PTY"),
}

enum class HostFilter(val label: String) {
    ALL("All"),
    LOCAL("Local"),
    WSL("WSL"),
    SSH("SSH"),
}

data class QuickActionMacro(
    val id: String = UUID.randomUUID().toString(),
    val label: String,
    val payload: String,
    val submitWithEnter: Boolean = true,
)

data class PairedGateway(
    val gatewayId: String,
    val gatewayUrl: String,
    val deviceId: String,
    val token: String,
    val deviceName: String,
    val permissionTier: String, // "FULL" or "READ_ONLY"
    val protocolVersion: Int = 1,
    val active: Boolean = false,
) {
    val isReadOnly: Boolean
        get() = permissionTier.equals("READ_ONLY", ignoreCase = true)

    val displayHost: String
        get() = runCatching {
            val uri = URI(gatewayUrl)
            uri.host ?: gatewayUrl
        }.getOrDefault(gatewayUrl)
}

data class AppPreferences(
    val fontSizeSp: Int = DEFAULT_FONT_SIZE_SP,
    val themeMode: AppThemeMode = AppThemeMode.DARK,
    val keepScreenOn: Boolean = true,
    val biometricLockEnabled: Boolean = false,
    val monitorServiceEnabled: Boolean = false,
    val customMacros: List<QuickActionMacro> = defaultCustomMacros(),
) {
    companion object {
        const val MIN_FONT_SIZE_SP = 8
        const val MAX_FONT_SIZE_SP = 22
        const val DEFAULT_FONT_SIZE_SP = 11

        fun defaultCustomMacros(): List<QuickActionMacro> = listOf(
            QuickActionMacro(
                id = "builtin-continue",
                label = "Continue",
                payload = "continue",
                submitWithEnter = true,
            ),
        )
    }
}

sealed interface PendingDeepLink {
    data class OpenSession(
        val hostId: String,
        val sessionId: String,
    ) : PendingDeepLink

    data class PairUri(
        val uri: String,
    ) : PendingDeepLink
}
