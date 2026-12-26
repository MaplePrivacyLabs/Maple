package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

@Composable
internal fun WorkRoot(frame: Screen) {
    Surface(Modifier.fillMaxSize(), color = ink.paper) {
        Box(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
            val state = frame.state
            when {
                frame.stopped -> Centered { MapleLogo(52, true); Text(s("Maple Work couldn’t start")) }
                state == null || state.stage == Stage.RESTORING || state.stage == Stage.SUSPENDED ->
                    Centered { MapleLogo(52, true); CircularProgressIndicator(Modifier.size(24.dp)) }
                else -> key(state.sessionScope) {
                    if (state.stage == Stage.SIGNED_OUT || state.stage == Stage.BLOCKED) SignIn(state)
                    else Workspace(frame, state)
                }
            }
        }
    }
}
