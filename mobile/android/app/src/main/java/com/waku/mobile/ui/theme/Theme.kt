package com.waku.mobile.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import com.waku.mobile.data.AppThemeMode

private val DarkColors = darkColorScheme(
    primary = Color(0xFF7CC4FA),
    onPrimary = Color(0xFF003252),
    primaryContainer = Color(0xFF0E4973),
    onPrimaryContainer = Color(0xFFCDE5FF),
    secondary = Color(0xFFA7C8DB),
    onSecondary = Color(0xFF103344),
    secondaryContainer = Color(0xFF234759),
    onSecondaryContainer = Color(0xFFD2EAF8),
    tertiary = Color(0xFFF6B96E),
    onTertiary = Color(0xFF472A00),
    tertiaryContainer = Color(0xFF5D3A09),
    onTertiaryContainer = Color(0xFFFFDDB7),
    background = Color(0xFF0D1117),
    onBackground = Color(0xFFE6EDF3),
    surface = Color(0xFF12171E),
    onSurface = Color(0xFFE6EDF3),
    surfaceVariant = Color(0xFF1C232D),
    onSurfaceVariant = Color(0xFF9AA7B5),
    surfaceContainerLowest = Color(0xFF090C10),
    surfaceContainerLow = Color(0xFF11161D),
    surfaceContainer = Color(0xFF161C24),
    surfaceContainerHigh = Color(0xFF1E2630),
    surfaceContainerHighest = Color(0xFF27303C),
    outline = Color(0xFF394452),
    outlineVariant = Color(0xFF262F3B),
    error = Color(0xFFFF7B72),
    onError = Color(0xFF4F0908),
    errorContainer = Color(0xFF5E1714),
    onErrorContainer = Color(0xFFFFDAD6),
)

private val LightColors = lightColorScheme(
    primary = Color(0xFF0F5E9C),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFD3E7FF),
    onPrimaryContainer = Color(0xFF001C36),
    secondary = Color(0xFF456173),
    onSecondary = Color(0xFFFFFFFF),
    secondaryContainer = Color(0xFFD0E5F5),
    onSecondaryContainer = Color(0xFF071E2C),
    tertiary = Color(0xFF945700),
    onTertiary = Color(0xFFFFFFFF),
    tertiaryContainer = Color(0xFFFFDDB5),
    onTertiaryContainer = Color(0xFF301900),
    background = Color(0xFFF6F8FA),
    onBackground = Color(0xFF1B1F24),
    surface = Color(0xFFFFFFFF),
    onSurface = Color(0xFF1B1F24),
    surfaceVariant = Color(0xFFEBF0F5),
    onSurfaceVariant = Color(0xFF505D6B),
    surfaceContainerLowest = Color(0xFFFFFFFF),
    surfaceContainerLow = Color(0xFFF4F7FA),
    surfaceContainer = Color(0xFFEDF2F7),
    surfaceContainerHigh = Color(0xFFE4EBF2),
    surfaceContainerHighest = Color(0xFFDCE4ED),
    outline = Color(0xFFB7C2CE),
    outlineVariant = Color(0xFFD6DFE8),
    error = Color(0xFFC9342B),
    onError = Color(0xFFFFFFFF),
    errorContainer = Color(0xFFFFDAD6),
    onErrorContainer = Color(0xFF410002),
)

object WakuStatusColors {
    val Online = Color(0xFF3FB950)
    val Warning = Color(0xFFD29922)
    val Attention = Color(0xFFF0883E)
    val Error = Color(0xFFF85149)
    val Exited = Color(0xFF8B949E)
    val TerminalBackground = Color(0xFF0B0F14)
}

private val WakuTypography = Typography(
    titleLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 20.sp,
        lineHeight = 26.sp,
    ),
    titleMedium = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 16.sp,
        lineHeight = 22.sp,
    ),
    titleSmall = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 14.sp,
        lineHeight = 20.sp,
    ),
    bodyMedium = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 14.sp,
        lineHeight = 20.sp,
    ),
    bodySmall = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 12.sp,
        lineHeight = 17.sp,
    ),
    labelMedium = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 12.sp,
        lineHeight = 16.sp,
    ),
    labelSmall = TextStyle(
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        fontSize = 11.sp,
        lineHeight = 14.sp,
    ),
)

@Composable
fun WakuMobileTheme(
    themeMode: AppThemeMode,
    content: @Composable () -> Unit,
) {
    val darkTheme = when (themeMode) {
        AppThemeMode.SYSTEM -> isSystemInDarkTheme()
        AppThemeMode.DARK -> true
        AppThemeMode.LIGHT -> false
    }

    MaterialTheme(
        colorScheme = if (darkTheme) DarkColors else LightColors,
        typography = WakuTypography,
        content = content,
    )
}
