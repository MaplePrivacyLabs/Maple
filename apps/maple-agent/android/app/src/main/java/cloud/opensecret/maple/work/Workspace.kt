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

/** Keep back actions on their originating page. A name or a task id alone
 * cannot distinguish two computers, or a phone chat from a remote task. */
internal sealed class Place(val depth: Int, val back: Intent? = Intent.Workspaces) {
    data object Home : Place(0, null)
    data object Computers : Place(1)
    data object Library : Place(1)
    data class Computer(val endpoint: String) : Place(1)
    data class PhoneChat(val id: String, val library: Boolean) : Place(if (library) 2 else 1, Intent.Projects)
    data class Task(val endpoint: String, val id: String, val direct: Boolean) :
        Place(if (direct) 1 else 2, if (direct) Intent.Workspaces else Intent.Projects)
}

internal val WorkState.place: Place get() {
    if (stage == Stage.COMPUTERS) return Place.Computers
    val conversation = chat
    val computer = selected
    if (phone != null) {
        val library = phone?.allChats == true
        return when {
            conversation != null -> Place.PhoneChat(conversation.id, library)
            library -> Place.Library
            else -> Place.Home
        }
    }
    // A direct shortcut joins a host and then opens a task. Don't flash
    // a connection screen or a project browser between these two replies.
    if (workspace.direct && busy && conversation == null) return Place.Home
    if (computer == null) return Place.Home
    return if (conversation == null) Place.Computer(computer.endpoint)
    else Place.Task(computer.endpoint, conversation.id, workspace.direct)
}

@Composable
internal fun Workspace(frame: Screen, state: WorkState) {
    val work = LocalWork.current
    var settings by remember { mutableStateOf(false) }
    var activity by remember { mutableStateOf(false) }
    var forget by remember { mutableStateOf<Peer?>(null) }
    var progress by remember { mutableStateOf(false) }
    var catalog by remember(state.sessionScope) { mutableStateOf<WorkCatalog?>(null) }
    val hasWorkspace = state.selected != null || state.phone != null
    LaunchedEffect(hasWorkspace, state.resuming, state.account?.services != null) {
        if (!state.resuming && hasWorkspace && catalog == null) {
            catalog = onWorker { state.account?.services?.workCatalog() }
        }
    }
    LaunchedEffect(state.resuming) {
        progress = false
        if (state.resuming) { delay(450); progress = true }
    }
    val home = remember { WorkspaceListState() }
    val place = state.place
    LaunchedEffect(place, state.phone != null, state.list.rows) { home.update(place, state) }
    var back by remember { mutableStateOf<Place?>(null) }
    val navigateBack: () -> Unit = { back = place }
    LaunchedEffect(back, place, state.ticket, state.busy, state.resuming) {
        val from = back ?: return@LaunchedEffect
        val intent = from.back
        if (from != place || intent == null || (!state.busy && work.dispatch(state, intent))) back = null
    }
    BackHandler(enabled = place.back != null) { navigateBack() }

    Box(Modifier.fillMaxSize()) {
        CompositionLocalProvider(LocalModelNames provides catalog?.names.orEmpty(), LocalCatalog provides catalog) {
            AnimatedContent(
                targetState = frame,
                contentKey = { it.state?.place },
                transitionSpec = {
                    val forward = (targetState.state?.place?.depth ?: 0) >= (initialState.state?.place?.depth ?: 0)
                    val enter = slideInHorizontally(tween(210)) { if (forward) it / 3 else -it / 5 } + fadeIn(tween(150))
                    val exit = slideOutHorizontally(tween(200)) { if (forward) -it / 5 else it / 3 } + fadeOut(tween(135))
                    enter togetherWith exit
                },
                label = "Workspace",
            ) { page ->
                val current = page.state ?: return@AnimatedContent
                val bell: @Composable () -> Unit = { ActivityButton(current) { activity = true } }
                when (current.place) {
                    Place.Home -> Workspaces(current, home, bell) { settings = true }
                    Place.Library -> PhoneLibrary(current, home, navigateBack)
                    Place.Computers -> Computers(current, navigateBack, bell, { settings = true }, { forget = it })
                    is Place.Computer -> if (current.stage == Stage.PROJECTS) {
                        Projects(current, navigateBack, bell) { forget = it }
                    } else Connecting(current, navigateBack) { forget = it }
                    is Place.Task, is Place.PhoneChat -> current.chat?.let {
                        Conversation(page, current, it, current.resuming && progress, navigateBack, bell) { settings = true }
                    }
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
                TextButton(back) { Text(s("Workspaces")) }
            }
        }
    }
}
