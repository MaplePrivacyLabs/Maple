package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.autofill.ContentType
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import kotlinx.coroutines.launch
import uniffi.maple_work_mobile.*

@Composable
internal fun AccountView(service: AccountServices, verified: () -> Unit, change: () -> Unit) {
    var loading by remember { mutableStateOf(true) }
    var retry by remember { mutableIntStateOf(0) }
    var profile by remember { mutableStateOf<AccountProfile?>(null) }
    LaunchedEffect(retry) {
        loading = true
        profile = onWorker { service.profile() }
        loading = false
    }
    val details = profile
    when {
        loading -> SmallSpinner()
        details == null -> RetryBlock(s("Couldn’t load your account.")) { retry++ }
        else -> {
            InfoBlock {
                details.name?.takeIf { it.isNotEmpty() }?.let { Detail(s("Name"), it, true) }
                details.email?.let {
                    Detail(s("Email"), it, true)
                    Detail(s("Email status"), s(if (details.verified) "Verified" else "Unverified"))
                }
                Detail(s("Sign-in method"), when (details.method) {
                    AccountLogin.EMAIL -> s("Email")
                    AccountLogin.GUEST -> s("Anonymous")
                    AccountLogin.GITHUB -> "GitHub"
                    AccountLogin.GOOGLE -> "Google"
                    AccountLogin.APPLE -> "Apple"
                })
                Detail(s("Joined"), dateLabel(details.joined, workLocale))
            }
            if (!details.verified && details.email != null) VerifyEmail(service, false) { retry++; verified() }
            if (details.password) RowAction(s("Change password"), Icons.Outlined.Key, action = change)
            TextButton({ retry++ }) { Text(s("Refresh")) }
        }
    }
}

@Composable
internal fun PasswordView(service: AccountServices) {
    var previous by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var confirmation by remember { mutableStateOf("") }
    var message by remember { mutableStateOf<String?>(null) }
    var saving by remember { mutableStateOf(false) }
    val focus = LocalFocusManager.current
    val scope = rememberCoroutineScope()
    val problem = when {
        password.isEmpty() -> null
        password.codePointCount(0, password.length) < 8 -> "Use at least 8 characters."
        password == previous -> "Choose a different password."
        confirmation.isNotEmpty() && confirmation != password -> "The new passwords don’t match."
        else -> null
    }
    val enabled = !saving && previous.isNotEmpty() && password.isNotEmpty() &&
        confirmation.isNotEmpty() && problem == null
    fun save() {
        if (!enabled) return
        val current = previous
        val next = password
        val confirm = confirmation
        previous = ""
        password = ""
        confirmation = ""
        saving = true
        message = null
        focus.clearFocus()
        scope.launch {
            try {
                message = onWorker { service.updatePassword(current, next, confirm) }.warning() ?: "Password updated."
            } finally { saving = false }
        }
    }
    WorkField(previous, { previous = it; message = null }, s("Current password"),
        Modifier.testTag("current-password").credential(ContentType.Password), enabled = !saving, secret = true)
    WorkField(password, { password = it; message = null }, s("New password"),
        Modifier.testTag("new-password").credential(ContentType.NewPassword), enabled = !saving, secret = true)
    WorkField(confirmation, { confirmation = it; message = null }, s("Confirm new password"),
        Modifier.testTag("confirm-password").credential(ContentType.NewPassword),
        enabled = !saving, secret = true, submit = { save() })
    problem?.let { Caption(s(it)) }
    Primary(s("Save password"), Modifier.testTag("save-password"), enabled, saving) { save() }
    message?.let { Caption(s(it)) }
}

private sealed interface Revocation {
    class Single(val item: DeviceSession) : Revocation
    class Others(val managed: Boolean) : Revocation
}

@Composable
internal fun DeviceSessions(service: AccountServices) {
    var retry by remember { mutableIntStateOf(0) }
    var devices by remember { mutableStateOf<List<DeviceSession>?>(null) }
    var includeManaged by remember { mutableStateOf(false) }
    var showEnded by remember { mutableStateOf(false) }
    var pending by remember { mutableStateOf<Revocation?>(null) }
    var message by remember { mutableStateOf<String?>(null) }
    var loading by remember { mutableStateOf(true) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(retry) {
        loading = true
        devices = onWorker { service.sessions() }
        loading = false
    }
    message?.let { Caption(s(it)) }
    val items = devices
    if (loading) { SmallSpinner(); return }
    if (items == null) { RetryBlock(s("Couldn’t load your devices.")) { retry++ }; return }
    val (active, ended) = items.partition { it.active }
    val others = active.filter { !it.current }
    SectionLabel(s("Active sessions"))
    if (active.isEmpty()) Caption(s("No active devices reported."))
    for (item in active) {
        key(item.key) {
            SessionCard(item) { pending = Revocation.Single(item) }
        }
    }
    if (others.isNotEmpty()) {
        if (others.any { it.managed }) ToggleRow(s("Include managed hosts"), includeManaged) { includeManaged = it }
        RowAction(s("Sign out other devices"), Icons.Outlined.DevicesOther,
            enabled = others.any { includeManaged || !it.managed }, danger = true) {
            pending = Revocation.Others(includeManaged)
        }
        Caption(s("Signing out a device ends its Maple session. Computer pairings are managed separately."))
    }
    if (ended.isNotEmpty()) {
        RowAction(s("Ended sessions"), if (showEnded) Icons.Outlined.ExpandLess else Icons.Outlined.ExpandMore) {
            showEnded = !showEnded
        }
        if (showEnded) for (item in ended) key(item.key) { SessionCard(item) {} }
    }
    TextButton({ includeManaged = false; retry++ }) { Text(s("Refresh")) }

    pending?.let { selection ->
        val (title, messageKey) = when (selection) {
            is Revocation.Single -> if (selection.item.managed) "Sign out this managed host?" to
                "Work on this managed host may stop. It will need approval to connect again."
                else "Sign out this device?" to "The selected device will need to sign in again."
            is Revocation.Others -> if (selection.managed) "Sign out all other devices and managed hosts?" to
                "Only this phone will stay signed in. Work on managed hosts may stop."
                else "Sign out all other devices?" to
                    "This phone and your managed hosts will stay signed in. All other devices will need to sign in again."
        }
        val target = (selection as? Revocation.Single)?.item
        val body = listOfNotNull(target?.name ?: target?.client, s(messageKey)).joinToString("\n\n")
        Confirm(s(title), body, s(if (target != null) "Sign out device" else "Sign out others"), { pending = null }, true) {
            pending = null
            includeManaged = false
            loading = true
            message = null
            scope.launch {
                val result = onWorker {
                    when (selection) {
                        is Revocation.Single -> service.signOutDevice(selection.item.key, true)
                        is Revocation.Others -> service.signOutOtherDevices(selection.managed, true)
                    }
                }
                message = result.warning() ?: "Signed out."
                retry++
            }
        }
    }
}

@Composable
private fun SessionCard(item: DeviceSession, signOut: () -> Unit) {
    val locale = workLocale
    InfoBlock {
        val title = when {
            item.current -> s("This phone")
            item.managed -> s("Managed host")
            else -> item.name ?: item.client ?: s("Maple session")
        }
        Text(title, style = label, color = ink.heading)
        listOfNotNull(item.name, item.client).distinct().filter { it.isNotBlank() && it != title }.forEach { Caption(it) }
        Detail(s("Signed in"), dateLabel(item.signedIn, locale, true))
        Detail(s("Last refreshed"), dateLabel(item.refreshed, locale, true))
        val revoked = item.revoked
        if (revoked != null) Detail(s("Revoked"), dateLabel(revoked, locale, true))
        else Detail(s(if (item.active) "Expires" else "Expired"), dateLabel(item.expires, locale, true))
        if (item.active && !item.current) TextButton(signOut) {
            Text(s("Sign out device"), color = MaterialTheme.colorScheme.error)
        }
    }
}
