package cloud.opensecret.maple.work

import androidx.activity.compose.BackHandler
import androidx.compose.animation.*
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import uniffi.maple_work_mobile.*

private val WorkState.depth get() = when (stage) {
    Stage.COMPUTERS -> 0
    Stage.CONVERSATION -> 2
    else -> 1
}

@Composable
internal fun Workspace(frame: Screen, state: WorkState) {
    val work = LocalWork.current
    var settings by remember { mutableStateOf(false) }
    var activity by remember { mutableStateOf(false) }
    var forget by remember { mutableStateOf<Peer?>(null) }
    var progress by remember { mutableStateOf(false) }
    var catalog by remember(state.sessionScope) { mutableStateOf<WorkCatalog?>(null) }
    LaunchedEffect(state.selected != null, state.resuming) {
        if (!state.resuming && state.selected != null && catalog == null) {
            catalog = onWorker { state.account?.services?.workCatalog() }
        }
    }
    LaunchedEffect(state.resuming) {
        progress = false
        if (state.resuming) { delay(450); progress = true }
    }
    var back by remember { mutableStateOf<Pair<String, String?>?>(null) }
    val navigateBack: () -> Unit = {
        state.selected?.let { back = it.endpoint to state.chat?.id }
    }
    LaunchedEffect(back, state.ticket, state.busy) {
        val place = back ?: return@LaunchedEffect
        if (state.selected?.endpoint != place.first || state.chat?.id != place.second) back = null
        else if (!state.busy && work.dispatch(state, if (place.second == null) Intent.Computers else Intent.Projects)) back = null
    }
    BackHandler(enabled = state.depth > 0) { navigateBack() }

    Box(Modifier.fillMaxSize()) {
        CompositionLocalProvider(LocalModelNames provides catalog?.names.orEmpty(), LocalCatalog provides catalog) {
            AnimatedContent(
                targetState = frame,
                contentKey = { page -> page.state?.let { Triple(it.depth, it.selected?.endpoint, it.chat?.id) } },
                transitionSpec = {
                    val forward = (targetState.state?.depth ?: 0) > (initialState.state?.depth ?: 0)
                    val enter = slideInHorizontally(tween(210)) { if (forward) it / 3 else -it / 5 } + fadeIn(tween(150))
                    val exit = slideOutHorizontally(tween(200)) { if (forward) -it / 5 else it / 3 } + fadeOut(tween(135))
                    enter togetherWith exit
                },
                label = "Workspace",
            ) { page ->
                val current = page.state ?: return@AnimatedContent
                val bell: @Composable () -> Unit = { ActivityButton(current) { activity = true } }
                when (current.stage) {
                    Stage.COMPUTERS -> Computers(current, bell, { settings = true }, { forget = it })
                    Stage.CONNECTING, Stage.DISCONNECTED -> Connecting(current, navigateBack) { forget = it }
                    Stage.PROJECTS -> Projects(current, navigateBack, bell) { forget = it }
                    Stage.CONVERSATION -> current.chat?.let {
                        Conversation(page, current, it, current.resuming && progress, navigateBack, bell)
                    }
                    else -> Unit
                }
            }
        }
        ActivityBanner(state, Modifier.align(Alignment.TopCenter).padding(top = 48.dp))
        if (progress && state.resuming && state.chat == null) {
            Surface(
                Modifier.align(Alignment.TopCenter).padding(top = 54.dp), color = ink.surface,
                shape = CircleShape, shadowElevation = 5.dp,
            ) {
                Row(Modifier.padding(horizontal = 16.dp, vertical = 9.dp), verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(15.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(8.dp))
                    Caption(s("Reconnecting…"))
                }
            }
        }
    }
    if (settings) Settings(state) { settings = false }
    if (activity) ActivitySheet(state) { activity = false }
    state.panel?.let {
        CompositionLocalProvider(LocalModelNames provides catalog?.names.orEmpty()) {
            WorkPanel(state, it, frame.rows.isNotEmpty(), frame.preview)
        }
    }
    forget?.let { peer ->
        Confirm(s("Forget this computer?"),
            s("Remove the pairing and unresolved receipt for %@ from this phone. Tasks keep running. Revoke this phone on the computer to remove its access.", peer.suffix),
            s("Forget computer"), { forget = null }, danger = true,
        ) {
            if (work.dispatch(state, Intent.Forget(peer.endpoint))) forget = null
        }
    }
}

internal val LocalModelNames = staticCompositionLocalOf { emptyMap<String, String>() }
internal val LocalCatalog = staticCompositionLocalOf<WorkCatalog?> { null }

@Composable
internal fun modelName(model: String?): String = model?.let { LocalModelNames.current[it] ?: it } ?: s("Choose model")

@Composable
private fun Connecting(state: WorkState, back: () -> Unit, forget: (Peer) -> Unit) {
    val work = LocalWork.current
    Column(Modifier.fillMaxSize()) {
        Header(up = back)
        Centered {
            val peer = state.selected ?: return@Centered
            if (state.stage == Stage.CONNECTING) {
                CircularProgressIndicator()
                Caption(s("Connecting…"))
            } else {
                Text(s("Couldn’t connect"), style = label)
                Caption(peer.name + " · " + peer.suffix)
                Status(state)
                if (state.retrying) Caption(s("Reconnecting…"))
                if (state.issue == Issue.Remote(Problem.REVOKED)) {
                    TextButton({ forget(peer) }) { Text(s("Forget computer")) }
                } else if (peer.pairing != PairState.NEW) {
                    Primary(s("Try again"), enabled = !state.busy) { work.dispatch(state, Intent.Reconnect) }
                }
                TextButton(back) { Text(s("Computers")) }
            }
        }
    }
}
