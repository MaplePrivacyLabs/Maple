package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.viewmodel.compose.viewModel
import kotlinx.coroutines.delay
import uniffi.maple_work_mobile.*

@Composable
internal fun WorkRoot(frame: Screen) {
    Surface(Modifier.fillMaxSize(), color = ink.paper) {
        val state = frame.state
        val browser = viewModel<LoginBrowser>()
        LaunchedEffect(state?.busy, state?.stage) {
            if (state?.stage != Stage.SIGNED_OUT || !state.busy) browser.cancel()
        }
        when {
            frame.stopped -> Centered { MapleLogo(52, true); Text(s("Maple Work couldn’t start")) }
            state == null || state.stage == Stage.RESTORING || state.stage == Stage.SUSPENDED -> LaunchView()
            else -> Box(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
                if (state.stage == Stage.SIGNED_OUT || state.stage == Stage.BLOCKED) SignIn(state, browser)
                else key(state.sessionScope) { Workspace(frame, state) }
            }
        }
    }
}

@Composable
private fun LaunchView() {
    // Match the system launch window, independent of the IME and status bar.
    val waiting by produceState(false) {
        delay(350)
        value = true
    }
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Icon(painterResource(R.drawable.maple_mark), null, Modifier.size(50.dp), tint = Maple)
        if (waiting) CircularProgressIndicator(Modifier.offset(y = 64.dp).size(24.dp))
    }
}
