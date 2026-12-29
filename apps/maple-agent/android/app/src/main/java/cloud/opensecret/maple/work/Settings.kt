package cloud.opensecret.maple.work

import androidx.activity.compose.BackHandler
import androidx.compose.animation.*
import androidx.compose.animation.core.tween
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ExitToApp
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale
import uniffi.maple_work_mobile.*

private enum class PreferencePage(val title: String) {
    MENU("Settings"), ACCOUNT("Account"), DEVICES("Signed-in devices"), USAGE("Usage and billing"),
    VOICE("Voice"), PASSWORD("Change password");

    val parent get() = when (this) { MENU -> null; PASSWORD -> ACCOUNT; else -> MENU }
}

internal fun dateLabel(stamp: Long, locale: Locale, time: Boolean = false): String {
    val style = if (time) DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)
        else DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM)
    return runCatching { style.withLocale(locale).withZone(ZoneId.systemDefault()).format(Instant.ofEpochSecond(stamp)) }
        .getOrDefault("—")
}

@Composable
internal fun Settings(state: WorkState, close: () -> Unit) {
    var page by remember { mutableStateOf(PreferencePage.MENU) }
    val leave: () -> Unit = { page.parent?.let { page = it } ?: close() }
    val work = LocalWork.current
    val available = !state.busy && !state.resuming
    val user = state.account
    val service = user?.services
    Dialog(onDismissRequest = leave, properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        BackHandler { leave() }
        Surface(Modifier.fillMaxSize(), color = ink.paper, contentColor = ink.text) {
            Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding(), horizontalAlignment = Alignment.CenterHorizontally) {
                Header(s(page.title), up = leave) {
                    if (page.parent != null) TextButton(close) { Text(s("Done")) }
                }
                AnimatedContent(
                    targetState = page, modifier = Modifier.widthIn(max = 650.dp).fillMaxSize(),
                    transitionSpec = {
                        val direction = if (targetState.parent == initialState) 1 else -1
                        (fadeIn(tween(160)) + slideInHorizontally(tween(200)) { direction * it / 5 }) togetherWith
                            (fadeOut(tween(130)) + slideOutHorizontally(tween(180)) { -direction * it / 8 })
                    }, label = "Settings",
                ) { path ->
                    if (path != PreferencePage.MENU && service == null) {
                        Centered { SmallSpinner(); Caption(s("Reconnecting…")) }
                    } else {
                        Column(
                            Modifier.fillMaxSize().verticalScroll(rememberScrollState())
                                .padding(start = 20.dp, end = 20.dp, top = 10.dp, bottom = 42.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            when (path) {
                                PreferencePage.MENU -> PreferencesMenu(state) { page = it }
                                PreferencePage.ACCOUNT -> AccountView(requireNotNull(service),
                                    verified = { if (available) work.dispatch(state, Intent.Discover) },
                                    change = { page = PreferencePage.PASSWORD })
                                PreferencePage.PASSWORD -> PasswordView(requireNotNull(service))
                                PreferencePage.DEVICES -> DeviceSessions(requireNotNull(service))
                                PreferencePage.USAGE -> UsageSettings(requireNotNull(service))
                                PreferencePage.VOICE -> VoiceSettings(requireNotNull(service))
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
internal fun SectionLabel(text: String) {
    Text(text, style = MaterialTheme.typography.titleMedium, color = ink.heading,
        modifier = Modifier.padding(top = 12.dp, start = 2.dp))
}

@Composable
internal fun InfoBlock(content: @Composable ColumnScope.() -> Unit) {
    Surface(Modifier.fillMaxWidth(), color = ink.sidebar, contentColor = ink.text, shape = RoundedCornerShape(16.dp)) {
        Column(Modifier.padding(15.dp), verticalArrangement = Arrangement.spacedBy(9.dp), content = content)
    }
}

@Composable
internal fun Detail(name: String, value: String, selectable: Boolean = false) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp)) {
        Caption(name, Modifier.weight(1f))
        Box(Modifier.weight(1.2f), contentAlignment = Alignment.CenterEnd) {
            if (selectable) SelectionContainer { Text(value, color = ink.heading, style = MaterialTheme.typography.bodyMedium) }
            else Text(value, color = ink.heading, style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
internal fun RetryBlock(message: String, retry: () -> Unit) {
    InfoBlock {
        Caption(message)
        TextButton(retry) { Text(s("Try again")) }
    }
}

@Composable
internal fun ToggleRow(title: String, value: Boolean, caption: String? = null, enabled: Boolean = true, change: (Boolean) -> Unit) {
    RowAction(title, caption = caption, enabled = enabled, end = {
        Switch(value, null, enabled = enabled)
    }) { change(!value) }
}

@Composable
internal fun <T> ValueMenu(
    title: String, icon: ImageVector?, value: T, options: List<Pair<T, String>>,
    enabled: Boolean = true, change: (T) -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    Box {
        RowAction(title, icon, options.find { it.first == value }?.second, enabled && options.isNotEmpty(),
            end = { Icon(Icons.Outlined.UnfoldMore, null, tint = ink.quiet) }) { open = true }
        DropdownMenu(open, { open = false }) {
            options.forEach { (id, name) ->
                DropdownMenuItem(text = { Text(name) }, onClick = { open = false; change(id) },
                    trailingIcon = { if (value == id) Icon(Icons.Outlined.Check, null, tint = ink.accent) })
            }
        }
    }
}

@Composable
private fun PreferencesMenu(state: WorkState, go: (PreferencePage) -> Unit) {
    val work = LocalWork.current
    val prefs = LocalPreferences.current
    val account = state.account
    var signOut by remember { mutableStateOf(false) }
    @Composable fun route(page: PreferencePage, icon: ImageVector, hint: String? = null) {
        RowAction(s(page.title), icon, hint, account?.services != null,
            end = { Icon(Icons.AutoMirrored.Outlined.KeyboardArrowRight, null, tint = ink.quiet) }) { go(page) }
    }
    SectionLabel(s("Your account"))
    route(PreferencePage.ACCOUNT, Icons.Outlined.AccountCircle, account?.email)
    route(PreferencePage.DEVICES, Icons.Outlined.Devices)
    route(PreferencePage.USAGE, Icons.Outlined.BarChart)
    SectionLabel(s("This phone"))
    ValueMenu(s("Appearance"), Icons.Outlined.Contrast, prefs.appearance,
        listOf("system" to s("System"), "dark" to s("Dark"), "light" to s("Light"))) {
        work.preferences { copy(appearance = it) }
    }
    ValueMenu(s("Language"), Icons.Outlined.Language, prefs.language, languages.map { it.first to s(it.second) }) {
        work.preferences { copy(language = it) }
    }
    route(PreferencePage.VOICE, Icons.Outlined.GraphicEq)
    ToggleRow(s("Summarize steps"), prefs.summaries) { work.preferences { copy(summaries = it) } }
    Caption(s("Summarizing the latest turn can use extra tokens on the computer. Saved summaries stay visible."))
    Spacer(Modifier.height(10.dp))
    RowAction(s("Sign out"), Icons.AutoMirrored.Outlined.ExitToApp, enabled = !state.busy, danger = true) { signOut = true }
    Caption(s(if (state.devRelay) "Maple Work Dev" else "Local server"))
    if (signOut) Confirm(s("Sign out of Maple Work?"),
        s("Unsent drafts will be cleared. Your paired computers stay saved for this account."),
        s("Sign out"), { signOut = false }, true) {
        signOut = false
        work.dispatch(state, Intent.SignOut)
    }
}

@Composable
private fun VoiceSettings(service: AccountServices) {
    val work = LocalWork.current
    val preferences = LocalPreferences.current
    val options = remember { speechOptions() }
    val voice = preferences.voice?.takeIf { id -> options.voices.any { it.id == id } } ?: options.defaultVoice
    val speed = preferences.speed.takeIf { it in options.speeds } ?: options.defaultSpeed
    var catalog by remember { mutableStateOf<WorkCatalog?>(null) }
    var loading by remember { mutableStateOf(true) }
    var check by remember { mutableIntStateOf(0) }
    LaunchedEffect(check) {
        loading = true
        catalog = onWorker { service.workCatalog() }
        loading = false
    }
    SectionLabel(s("Read aloud"))
    ValueMenu(s("Reading voice"), Icons.Outlined.RecordVoiceOver, voice, options.voices.map { it.id to it.label }) {
        work.preferences { copy(voice = it) }
    }
    val locale = workLocale
    ValueMenu(s("Speed"), Icons.Outlined.Speed, speed, options.speeds.map { speed ->
        speed to java.text.NumberFormat.getInstance(locale).format(speed) + "×"
    }) { work.preferences { copy(speed = it) } }
    SectionLabel(s("Your account"))
    InfoBlock {
        catalog?.let {
            Detail(s("Dictation"), s(if (it.transcription) "Available" else "Unavailable"))
            Detail(s("Read aloud"), s(if (it.speech) "Available" else "Unavailable"))
        }
        if (loading) SmallSpinner()
        else TextButton({ check++ }) { Text(s("Check availability")) }
    }
}
