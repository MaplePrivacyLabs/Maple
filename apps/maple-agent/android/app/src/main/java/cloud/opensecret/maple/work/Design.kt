package cloud.opensecret.maple.work

import android.content.Context
import android.content.res.Configuration
import android.text.format.Formatter
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.util.Locale

internal val Maple = Color(0xFFFF9771)
internal val Display = FontFamily(Font(R.font.array_regular))
internal val Chrome = FontFamily(
    Font(R.font.manrope_medium, FontWeight.Medium),
    Font(R.font.manrope_semibold, FontWeight.SemiBold),
)
internal val Mono = FontFamily(Font(R.font.geistmono_regular))

@Immutable
internal class Ink(dark: Boolean) {
    private fun choose(night: Boolean, light: Long, dark: Long) = Color(if (night) dark else light)
    val paper = choose(dark, 0xFFFFFFFF, 0xFF18181C)
    val sidebar = choose(dark, 0xFFF7F7F9, 0xFF1E1E24)
    val surface = choose(dark, 0xFFFFFFFF, 0xFF27272E)
    val input = choose(dark, 0xFFFFFFFF, 0xFF1C1C22)
    val bubble = choose(dark, 0xFFE8E8ED, 0xFF27272E)
    val code = choose(dark, 0xFFF7F7F9, 0xFF141416)
    val tray = choose(dark, 0xFFF7F7F9, 0xFF222228)
    val border = choose(dark, 0xFFE8E8ED, 0xFF3A3A44)
    val text = choose(dark, 0xFF171717, 0xFFD1D2DC)
    val heading = choose(dark, 0xFF171717, 0xFFE8E8ED)
    val display = choose(dark, 0xFF474854, 0xFFBABCCB)
    val quiet = choose(dark, 0xFF62636E, 0xFFBABCCB)
    val accent = choose(dark, 0xFFAE4018, 0xFFFFA88A)
    val iconTile = choose(dark, 0xFFFFE8E0, 0xFF3A2118)
    val green = choose(dark, 0xFF137D3E, 0xFF4FC298)
}

private val LocalInk = staticCompositionLocalOf { Ink(false) }
internal val ink: Ink @Composable get() = LocalInk.current
internal val small get() = TextStyle(fontFamily = Chrome, fontSize = 13.sp, lineHeight = 19.sp)
internal val label get() = TextStyle(fontFamily = Chrome, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
private val placeholders = Regex("%(?:@|(?:ll|l)?[diu]|(?:[0-9]+[.])?[0-9]*[fg]|%)")

// Only resource lookups use the selected language. Compose needs the Activity
// in LocalContext for result launchers, and dialogs install their own context.
internal class WorkStrings(private val context: Context) {
    val locale: Locale = context.resources.configuration.locales[0]

    fun fileSize(bytes: Long): String = Formatter.formatShortFileSize(context, bytes)

    fun text(key: String, vararg args: Any): String {
        val resource = workString(key)
        val template = if (resource == 0) key else context.getString(resource)
        if (args.isEmpty()) return template
        var at = 0
        return placeholders.replace(template) {
            if (it.value == "%%") "%" else args.getOrNull(at++)?.toString().orEmpty()
        }
    }
}

internal val LocalStrings = staticCompositionLocalOf<WorkStrings> { error("Missing Work strings") }

@Composable
internal fun s(key: String, vararg args: Any): String = LocalStrings.current.text(key, *args)

internal val workLocale: Locale @Composable get() = LocalStrings.current.locale

@Composable
internal fun WorkTheme(preferences: Preferences, content: @Composable (Boolean) -> Unit) {
    val dark = when (preferences.appearance) {
        "dark" -> true
        "light" -> false
        else -> isSystemInDarkTheme()
    }
    val colors = remember(dark) { Ink(dark) }
    val context = LocalContext.current
    val config = LocalConfiguration.current
    val strings = remember(context, config, preferences.language) {
        val localized = if (preferences.language == "system") context else {
            val selected = Configuration(config).apply { setLocale(Locale.forLanguageTag(preferences.language)) }
            context.createConfigurationContext(selected)
        }
        WorkStrings(localized)
    }
    val base = if (dark) darkColorScheme() else lightColorScheme()
    val scheme = base.copy(
        primary = colors.accent, onPrimary = colors.paper, primaryContainer = colors.iconTile,
        onPrimaryContainer = colors.heading, secondary = colors.accent, secondaryContainer = colors.bubble,
        onSecondaryContainer = colors.text, background = colors.paper, onBackground = colors.text,
        surface = colors.paper, onSurface = colors.text, surfaceVariant = colors.tray,
        onSurfaceVariant = colors.quiet, surfaceContainer = colors.sidebar,
        surfaceContainerLow = colors.sidebar, surfaceContainerHigh = colors.surface,
        surfaceContainerHighest = colors.bubble, surfaceTint = Color.Transparent,
        outline = colors.quiet, outlineVariant = colors.border,
    )
    val type = remember {
        Typography(
            bodyLarge = TextStyle(fontFamily = Chrome, fontSize = 16.sp, lineHeight = 24.sp),
            bodyMedium = TextStyle(fontFamily = Chrome, fontSize = 14.sp, lineHeight = 21.sp),
            bodySmall = small, titleMedium = label, labelLarge = label,
            titleLarge = TextStyle(fontFamily = Chrome, fontSize = 23.sp, fontWeight = FontWeight.SemiBold),
        )
    }
    CompositionLocalProvider(LocalInk provides colors, LocalStrings provides strings) {
        MaterialTheme(colorScheme = scheme, typography = type) { content(dark) }
    }
}

@Composable
internal fun MapleLogo(width: Int = 96, mark: Boolean = false) {
    Icon(
        painterResource(if (mark) R.drawable.maple_mark else R.drawable.maple_wordmark),
        contentDescription = null, tint = ink.display,
        modifier = Modifier.width(width.dp).aspectRatio(if (mark) 1f else 4.96f),
    )
}

@Composable
internal fun Primary(
    title: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    busy: Boolean = false,
    press: () -> Unit,
) {
    Button(
        onClick = press, enabled = enabled && !busy, modifier = modifier.fillMaxWidth().heightIn(min = 52.dp),
        colors = ButtonDefaults.buttonColors(
            containerColor = Maple, contentColor = Color(0xFF201D1D),
            disabledContainerColor = Maple.copy(alpha = .44f),
        ),
        shape = RoundedCornerShape(17.dp),
    ) {
        if (busy) CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp, color = ink.text)
        else Text(title, style = label)
    }
}

@Composable
internal fun ToolButton(
    icon: ImageVector,
    name: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    tinted: Boolean = false,
    action: () -> Unit,
) {
    IconButton(onClick = action, enabled = enabled, modifier = modifier) {
        Icon(icon, name, Modifier.size(22.dp), tint = when {
            !enabled -> ink.quiet.copy(alpha = .4f)
            tinted -> ink.accent
            else -> ink.text
        })
    }
}

@Composable
internal fun SectionTitle(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier.padding(top = 12.dp, bottom = 6.dp), style = label, color = ink.quiet)
}

@Composable
internal fun ScreenTitle(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, fontFamily = Display, color = ink.display, fontSize = 32.sp, lineHeight = 38.sp)
}

@Composable
internal fun Caption(text: String, modifier: Modifier = Modifier, lines: Int = Int.MAX_VALUE) {
    Text(text, modifier, style = small, color = ink.quiet, maxLines = lines, overflow = TextOverflow.Ellipsis)
}

@Composable
internal fun Dot(color: Color) {
    Box(Modifier.size(8.dp).background(color, CircleShape))
}

@Composable
internal fun Centered(content: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier.fillMaxSize().padding(24.dp), verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally, content = content,
    )
}
