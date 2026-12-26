package cloud.opensecret.maple.work

import android.content.ActivityNotFoundException
import android.net.Uri
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.browser.customtabs.CustomTabsIntent
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import uniffi.maple_work_mobile.*

/** Only the attempt survives an Activity rotation. No credentials, browser
 * URL, or login state goes into a Bundle or SavedStateHandle. */
internal class LoginBrowser : ViewModel() {
    private var attempt by mutableStateOf<BrowserSignIn?>(null)
    private var waiter: Job? = null
    val waiting get() = attempt != null
    var failed by mutableStateOf(false)
        private set
    var page by mutableStateOf<Uri?>(null)
        private set

    fun start(work: WorkClient, state: WorkState, provider: SignInProvider, locale: String): Boolean {
        if (waiting || !state.devRelay || state.busy || state.stage != Stage.SIGNED_OUT) return false
        failed = false
        val login = browserSignIn(provider, locale)
        if (!work.dispatch(state, Intent.Browser(login))) {
            login.cancel()
            login.close()
            return false
        }
        attempt = login
        waiter = viewModelScope.launch {
            val start = onWorker { login.startUrl() }?.let(Uri::parse)
            if (attempt !== login) return@launch
            if (start == null) cancel()
            else if (start.scheme == "https" && start.authority == "auth-dev.maple.ai" && start.path == "/agent/start") page = start
            else unavailable()
        }
        return true
    }

    fun opened() { page = null }

    fun unavailable() {
        failed = true
        cancel()
    }

    fun cancel() {
        page = null
        val login = attempt ?: return
        val waitingForUrl = waiter
        attempt = null
        waiter = null
        login.cancel()
        // Don't dispose the JNA handle while a dispatched worker is about
        // to read the start URL. Cancellation wakes that waiter too.
        if (waitingForUrl == null) login.close() else {
            waitingForUrl.invokeOnCompletion { login.close() }
            waitingForUrl.cancel()
        }
    }

    override fun onCleared() = cancel()
}

@Composable
internal fun BrowserOptions(state: WorkState, browser: LoginBrowser, clear: () -> Unit) {
    val activity = LocalActivity.current
    val language = workLocale.language
    val work = LocalWork.current
    val page = browser.page
    LaunchedEffect(page) {
        if (page != null && activity != null) {
            browser.opened()
            try {
                CustomTabsIntent.Builder()
                    .setShowTitle(true)
                    .setShareState(CustomTabsIntent.SHARE_STATE_OFF)
                    .build().launchUrl(activity, page)
            } catch (_: ActivityNotFoundException) {
                browser.unavailable()
            } catch (_: SecurityException) {
                browser.unavailable()
            }
        }
    }
    if (browser.waiting) {
        BackHandler { browser.cancel() }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
            Spacer(Modifier.width(12.dp))
            Caption(s("Waiting for browser…"), Modifier.weight(1f))
            TextButton({ browser.cancel() }) { Text(s("Cancel")) }
        }
    } else {
        if (browser.failed) Caption(s("Browser sign-in didn’t finish. Try again."))
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
            HorizontalDivider(Modifier.weight(1f), color = ink.border)
            Caption(s("Or continue with"))
            HorizontalDivider(Modifier.weight(1f), color = ink.border)
        }
        BoxWithConstraints(Modifier.fillMaxWidth()) {
            // Keep all provider names on one line, even with large text on small phones.
            val perButton = (maxWidth - 18.dp) / 3
            FlowRow(
                maxItemsInEachRow = if (perButton < 80.dp * LocalDensity.current.fontScale) 1 else 3,
                horizontalArrangement = Arrangement.spacedBy(9.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                for ((name, provider) in listOf("Apple" to SignInProvider.APPLE,
                    "Google" to SignInProvider.GOOGLE, "GitHub" to SignInProvider.GITHUB)) {
                    FilledTonalButton(
                        { if (browser.start(work, state, provider, language)) clear() },
                        Modifier.weight(1f).heightIn(min = 48.dp).testTag("oauth-${name.lowercase()}"),
                        enabled = !state.busy,
                        contentPadding = PaddingValues(horizontal = 5.dp),
                    ) { Text(name) }
                }
            }
        }
    }
}
