package cloud.opensecret.maple.work

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.autofill.ContentType
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentType
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.maple_work_mobile.*

internal val languages = listOf("system" to "System", "en" to "English", "es" to "Español", "de" to "Deutsch", "ko" to "한국어")

@Composable
internal fun LanguageMenu() {
    val work = LocalWork.current
    val current = LocalPreferences.current.language
    var expanded by remember { mutableStateOf(false) }
    Box {
        ToolButton(Icons.Outlined.Language, s("Language"), Modifier.background(ink.sidebar, CircleShape)) { expanded = true }
        DropdownMenu(expanded, { expanded = false }) {
            languages.forEach { (code, name) ->
                DropdownMenuItem(
                    text = { Text(s(name)) },
                    trailingIcon = { if (current == code) Icon(Icons.Outlined.Check, null) },
                    onClick = {
                        expanded = false
                        work.preferences { copy(language = code) }
                    },
                )
            }
        }
    }
}

// Opt in only for account credentials. Pairing and verification codes
// also use obscured text fields but must never be offered as passwords.
internal fun Modifier.credential(type: ContentType) = semantics { contentType = type }
internal val signInEmail = ContentType.Username + ContentType.EmailAddress
internal val registrationEmail = ContentType.NewUsername + ContentType.EmailAddress

@Composable
internal fun WorkField(
    value: String, change: (String) -> Unit, title: String,
    modifier: Modifier = Modifier, enabled: Boolean = true, secret: Boolean = false,
    email: Boolean = false, next: (() -> Unit)? = null, submit: (() -> Unit)? = null,
) {
    OutlinedTextField(
        value, change, modifier.fillMaxWidth(), enabled = enabled, label = { Text(title) },
        singleLine = true, shape = RoundedCornerShape(15.dp),
        visualTransformation = if (secret) PasswordVisualTransformation() else VisualTransformation.None,
        keyboardOptions = KeyboardOptions(
            autoCorrectEnabled = false,
            keyboardType = when { secret -> KeyboardType.Password; email -> KeyboardType.Email; else -> KeyboardType.Text },
            imeAction = if (next != null) ImeAction.Next else ImeAction.Done,
        ),
        keyboardActions = KeyboardActions(
            onNext = { next?.invoke() },
            onDone = { if (submit != null) submit() else defaultKeyboardAction(ImeAction.Done) },
        ),
        colors = OutlinedTextFieldDefaults.colors(unfocusedBorderColor = ink.border),
    )
}

@Composable
internal fun SignIn(state: WorkState, browser: LoginBrowser) {
    val work = LocalWork.current
    val focus = LocalFocusManager.current
    val passwordFocus = remember { FocusRequester() }
    val confirmFocus = remember { FocusRequester() }
    var registering by remember { mutableStateOf(false) }
    var confirmation by remember { mutableStateOf("") }
    // Keep credentials out of Bundles, saved-state registries and preferences.
    var email by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    val blocked = state.stage == Stage.BLOCKED
    val clear: () -> Unit = {
        password = ""
        confirmation = ""
        focus.clearFocus()
    }
    val login: () -> Unit = {
        val action = if (registering) Intent.Register(email.trim(), password, confirmation)
            else Intent.SignIn(email.trim(), password)
        if (work.dispatch(state, action)) clear()
    }
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Column(
            Modifier.widthIn(max = 500.dp).fillMaxWidth().verticalScroll(rememberScrollState()).padding(26.dp),
            verticalArrangement = Arrangement.spacedBy(18.dp),
        ) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                MapleLogo(138)
                LanguageMenu()
            }
            Text(
                s(when { blocked -> "Restore your account"; registering -> "Create your Maple account"; else -> "Sign in to Maple Work" }),
                style = MaterialTheme.typography.titleLarge, color = ink.heading, fontSize = 25.sp,
            )
            if (blocked) {
                Status(state)
                if (state.issue != Issue.ClearFailed) Primary(s("Try again"), busy = state.busy) {
                    work.dispatch(state, Intent.Restore)
                }
                TextButton({ work.dispatch(state, Intent.SignOut) }, Modifier.fillMaxWidth(), enabled = !state.busy) {
                    Text(s("Sign out"))
                }
            } else {
                WorkField(email, { email = it }, s("Email"),
                    Modifier.testTag("email").credential(if (registering) registrationEmail else signInEmail),
                    !state.busy, email = true, next = { passwordFocus.requestFocus() })
                WorkField(password, { password = it }, s("Password"), Modifier.focusRequester(passwordFocus)
                    .testTag("password").credential(if (registering) ContentType.NewPassword else ContentType.Password),
                    !state.busy, secret = true,
                    next = if (registering) ({ confirmFocus.requestFocus() }) else null, submit = login)
                if (registering) {
                    Caption(s("Use 8 to 64 characters."))
                    WorkField(confirmation, { confirmation = it }, s("Confirm password"),
                        Modifier.focusRequester(confirmFocus).testTag("confirmation").credential(ContentType.NewPassword),
                        !state.busy, secret = true, submit = login)
                }
                Status(state)
                if (!browser.waiting) {
                    Column {
                        Primary(s(if (registering) "Create account" else "Sign in"),
                            Modifier.testTag(if (registering) "register" else "sign-in"), busy = state.busy, press = login)
                        TextButton({ clear(); registering = !registering },
                            Modifier.fillMaxWidth().testTag("switch-auth"), enabled = !state.busy) {
                            Text(s(if (registering) "I already have an account" else "Create an account"), color = ink.heading)
                        }
                    }
                }
                if (state.devRelay) BrowserOptions(state, browser, clear)
            }
            Row(horizontalArrangement = Arrangement.spacedBy(9.dp), verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Outlined.Devices, null, Modifier.size(18.dp), tint = ink.quiet)
                Caption(s(when (BuildConfig.FLAVOR) {
                    "dev" -> "Maple Work Dev · Dev accounts only"
                    "relay" -> "Dev relay · Test account only"
                    else -> "Local server · Test account only"
                }))
            }
        }
    }
}
