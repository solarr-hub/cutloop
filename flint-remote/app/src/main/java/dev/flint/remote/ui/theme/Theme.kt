package dev.flint.remote.ui.theme

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.flint.remote.data.ThemeMode

/** Ember: warm orange on deep ink. Built for a dark living room first. */
object Ember {
    val Orange = Color(0xFFFF7A1A)
    val OrangeDeep = Color(0xFFF2550F)
    val Amber = Color(0xFFFFB547)
    val Live = Color(0xFF3DD68C)
    val Warn = Color(0xFFFFB547)
    val Down = Color(0xFFFF5D5D)
}

private val DarkColors = darkColorScheme(
    primary = Ember.Orange,
    onPrimary = Color(0xFF1C0D02),
    primaryContainer = Color(0xFF3B200C),
    onPrimaryContainer = Color(0xFFFFD9BF),
    secondary = Ember.Amber,
    onSecondary = Color(0xFF231400),
    secondaryContainer = Color(0xFF2E2A26),
    onSecondaryContainer = Color(0xFFF1E3D6),
    tertiary = Color(0xFF8FC7FF),
    background = Color(0xFF0E0F13),
    onBackground = Color(0xFFECEDEF),
    surface = Color(0xFF0E0F13),
    onSurface = Color(0xFFECEDEF),
    surfaceVariant = Color(0xFF22252D),
    onSurfaceVariant = Color(0xFFA4A8B1),
    surfaceContainerLowest = Color(0xFF0A0B0E),
    surfaceContainerLow = Color(0xFF14161B),
    surfaceContainer = Color(0xFF181A20),
    surfaceContainerHigh = Color(0xFF1F2229),
    surfaceContainerHighest = Color(0xFF282C34),
    outline = Color(0xFF3B3F49),
    outlineVariant = Color(0xFF2A2E36),
    error = Ember.Down,
    onError = Color(0xFF2A0606),
    errorContainer = Color(0xFF3A1414),
    onErrorContainer = Color(0xFFFFD6D6),
    inverseSurface = Color(0xFFECEDEF),
    inverseOnSurface = Color(0xFF15171C),
)

private val LightColors = lightColorScheme(
    primary = Color(0xFFDF5E0B),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFFFE2CF),
    onPrimaryContainer = Color(0xFF4A1E00),
    secondary = Color(0xFFB86E00),
    onSecondary = Color.White,
    secondaryContainer = Color(0xFFEFE7DE),
    onSecondaryContainer = Color(0xFF2C2117),
    tertiary = Color(0xFF2F6DA8),
    background = Color(0xFFF6F3EF),
    onBackground = Color(0xFF1A1B1E),
    surface = Color(0xFFF6F3EF),
    onSurface = Color(0xFF1A1B1E),
    surfaceVariant = Color(0xFFE7E1DA),
    onSurfaceVariant = Color(0xFF5B5F66),
    surfaceContainerLowest = Color.White,
    surfaceContainerLow = Color(0xFFFBF9F6),
    surfaceContainer = Color(0xFFF0EBE5),
    surfaceContainerHigh = Color(0xFFE9E3DC),
    surfaceContainerHighest = Color(0xFFE1DAD2),
    outline = Color(0xFFC8C1B9),
    outlineVariant = Color(0xFFDDD6CE),
    error = Color(0xFFC62828),
    errorContainer = Color(0xFFFFDAD6),
    onErrorContainer = Color(0xFF410002),
)

private val FlintTypography = Typography().run {
    copy(
        headlineMedium = headlineMedium.copy(fontWeight = FontWeight.SemiBold, letterSpacing = (-0.4).sp),
        headlineSmall = headlineSmall.copy(fontWeight = FontWeight.SemiBold, letterSpacing = (-0.2).sp),
        titleLarge = titleLarge.copy(fontWeight = FontWeight.SemiBold),
        titleMedium = titleMedium.copy(fontWeight = FontWeight.SemiBold),
        labelLarge = labelLarge.copy(fontWeight = FontWeight.SemiBold),
        labelMedium = labelMedium.copy(fontWeight = FontWeight.Medium, letterSpacing = 0.2.sp),
    )
}

private val FlintShapes = Shapes(
    extraSmall = RoundedCornerShape(8.dp),
    small = RoundedCornerShape(12.dp),
    medium = RoundedCornerShape(18.dp),
    large = RoundedCornerShape(24.dp),
    extraLarge = RoundedCornerShape(32.dp),
)

@Composable
fun FlintTheme(
    theme: ThemeMode,
    dynamicColor: Boolean,
    content: @Composable () -> Unit,
) {
    val dark = when (theme) {
        ThemeMode.SYSTEM -> isSystemInDarkTheme()
        ThemeMode.DARK -> true
        ThemeMode.LIGHT -> false
    }
    val context = LocalContext.current
    val colors = when {
        dynamicColor && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ->
            if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        dark -> DarkColors
        else -> LightColors
    }
    MaterialTheme(colorScheme = colors, typography = FlintTypography, shapes = FlintShapes, content = content)
}

/** Monospace-ish small label style for IPs and model codes. */
val TechLabel = TextStyle(fontSize = 12.sp, letterSpacing = 0.3.sp, fontWeight = FontWeight.Medium)
