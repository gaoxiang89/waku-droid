package com.waku.mobile.ui.theme

import android.app.Activity
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import androidx.core.view.WindowCompat
import com.waku.mobile.R
import com.waku.mobile.data.AppThemeMode

val WakuMonoFontFamily = FontFamily(
    Font(R.font.jetbrains_mono_regular, FontWeight.Normal),
    Font(R.font.jetbrains_mono_regular, FontWeight.Medium),
    Font(R.font.jetbrains_mono_bold, FontWeight.SemiBold),
    Font(R.font.jetbrains_mono_bold, FontWeight.Bold),
)

// Obsidian / Ghostty-inspired dark palette: terminal canvas & chrome share one continuous dark depth.
private val DarkColors = darkColorScheme(
    primary = Color(0xFF7AA2F7),
    onPrimary = Color(0xFF0A1628),
    primaryContainer = Color(0xFF1B2B4B),
    onPrimaryContainer = Color(0xFFD6E4FF),
    secondary = Color(0xFF9ECE6A),
    onSecondary = Color(0xFF112008),
    secondaryContainer = Color(0xFF1F2A38),
    onSecondaryContainer = Color(0xFFD3E1F4),
    tertiary = Color(0xFFE0AF68),
    onTertiary = Color(0xFF2E1E04),
    tertiaryContainer = Color(0xFF3A2A12),
    onTertiaryContainer = Color(0xFFFFE0B2),
    background = Color(0xFF0C0F14),
    onBackground = Color(0xFFE6EDF3),
    surface = Color(0xFF10141B),
    onSurface = Color(0xFFE6EDF3),
    surfaceVariant = Color(0xFF181E29),
    onSurfaceVariant = Color(0xFF8B98AB),
    surfaceContainerLowest = Color(0xFF080A0E),
    surfaceContainerLow = Color(0xFF10141B),
    surfaceContainer = Color(0xFF151B24),
    surfaceContainerHigh = Color(0xFF1C2330),
    surfaceContainerHighest = Color(0xFF252E3E),
    outline = Color(0xFF2E384A),
    outlineVariant = Color(0xFF1E2532),
    error = Color(0xFFF7768E),
    onError = Color(0xFF3B0913),
    errorContainer = Color(0xFF3E1721),
    onErrorContainer = Color(0xFFFFD6DF),
)

private val LightColors = lightColorScheme(
    primary = Color(0xFF2457C5),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFDCE7FF),
    onPrimaryContainer = Color(0xFF091E4A),
    secondary = Color(0xFF3D5A80),
    onSecondary = Color(0xFFFFFFFF),
    secondaryContainer = Color(0xFFE3ECF7),
    onSecondaryContainer = Color(0xFF11263F),
    tertiary = Color(0xFF9A6700),
    onTertiary = Color(0xFFFFFFFF),
    tertiaryContainer = Color(0xFFFFE8B6),
    onTertiaryContainer = Color(0xFF332000),
    background = Color(0xFFF5F7FA),
    onBackground = Color(0xFF14181F),
    surface = Color(0xFFFFFFFF),
    onSurface = Color(0xFF14181F),
    surfaceVariant = Color(0xFFEAEEF4),
    onSurfaceVariant = Color(0xFF566375),
    surfaceContainerLowest = Color(0xFFFFFFFF),
    surfaceContainerLow = Color(0xFFF1F4F8),
    surfaceContainer = Color(0xFFE9EEF5),
    surfaceContainerHigh = Color(0xFFE0E7F0),
    surfaceContainerHighest = Color(0xFFD5DFEC),
    outline = Color(0xFFBCC6D4),
    outlineVariant = Color(0xFFDCE3EC),
    error = Color(0xFFCF222E),
    onError = Color(0xFFFFFFFF),
    errorContainer = Color(0xFFFFDDE0),
    onErrorContainer = Color(0xFF47040B),
)

object WakuStatusColors {
    val Online = Color(0xFF73DACA)
    val Warning = Color(0xFFE0AF68)
    val Attention = Color(0xFFFF9E64)
    val Error = Color(0xFFF7768E)
    val Exited = Color(0xFF6B778D)
    val TerminalBackground = Color(0xFF0C0F14)
    val TerminalChrome = Color(0xFF11151D)
    val TerminalChromeElevated = Color(0xFF181E29)
    val TerminalKeySurface = Color(0xFF1C2330)
    val TerminalKeyPressed = Color(0xFF283244)
    val TerminalForeground = Color(0xFFE6EDF3)
    val TerminalMuted = Color(0xFF8B98AB)
    val TerminalHairline = Color(0xFF1D2432)
}

private val WakuTypography = Typography(
    titleLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 20.sp,
        lineHeight = 26.sp,
        letterSpacing = (-0.2).sp,
    ),
    titleMedium = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 15.sp,
        lineHeight = 20.sp,
        letterSpacing = (-0.1).sp,
    ),
    titleSmall = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 14.sp,
        lineHeight = 19.sp,
    ),
    bodyMedium = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 14.sp,
        lineHeight = 20.sp,
    ),
    bodySmall = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 12.sp,
        lineHeight = 16.sp,
    ),
    labelMedium = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 12.sp,
        lineHeight = 15.sp,
    ),
    labelSmall = TextStyle(
        fontFamily = WakuMonoFontFamily,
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

    val view = LocalView.current
    if (!view.isInEditMode) {
        SideEffect {
            val window = (view.context as? Activity)?.window ?: return@SideEffect
            val insetsController = WindowCompat.getInsetsController(window, view)
            insetsController.isAppearanceLightStatusBars = !darkTheme
            insetsController.isAppearanceLightNavigationBars = !darkTheme
        }
    }

    MaterialTheme(
        colorScheme = if (darkTheme) DarkColors else LightColors,
        typography = WakuTypography,
        content = content,
    )
}
