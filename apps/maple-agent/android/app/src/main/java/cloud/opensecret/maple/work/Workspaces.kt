package cloud.opensecret.maple.work

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

internal val ActivityItem.needsReview: Boolean get() =
    kind == ActivityKind.PERMISSION || kind == ActivityKind.QUESTION

/** Scoped to the signed-in composition, never written to savedInstanceState.
 * Keep scroll, expansion and a few titles while joining a workspace, not a
 * frame, a transcript or an old dispatch ticket. */
@Stable
internal class WorkspaceListState {
    val scroll = LazyListState()
    val libraryScroll = LazyListState()
    var query by mutableStateOf("")
    var phoneOpen by mutableStateOf(true)
    val computers = mutableStateMapOf<String, Boolean>()
    private val folders = mutableStateMapOf<Pair<String, String>, Boolean>()
    var selection by mutableStateOf<Place?>(null)
        private set
    var recent by mutableStateOf(PhoneRecents())
        private set

    fun expanded(space: WorkspaceHost, project: WorkspaceProject): Boolean =
        folders[space.endpoint to project.root] ?: (space.projects.firstOrNull()?.root == project.root)

    fun expand(space: WorkspaceHost, project: WorkspaceProject, value: Boolean) {
        folders[space.endpoint to project.root] = value
    }

    fun update(place: Place, state: WorkState) {
        if (place is Place.PhoneChat || place is Place.Task) selection = place
        if (place is Place.PhoneChat) phoneOpen = true
        if (state.phone != null) recent = state.list.rows.phoneRecents(selection)
        if (place != Place.Library && (place !is Place.PhoneChat || !place.library)) query = ""
    }
}

// Keep the phone section in place while Rust joins a computer and switches
// the meaning of state.list from phone history to that computer’s task list.
internal data class PhoneRecents(
    val chats: List<TaskSummary> = emptyList(),
    val more: Boolean = false,
    val waiting: TaskSummary? = null,
)

private fun List<TaskSummary>.phoneRecents(selection: Place?) =
    PhoneRecents(recentChats(selection), size > 3, firstOrNull { it.waiting })

internal fun List<TaskSummary>.recentChats(selection: Place?): List<TaskSummary> {
    val visible = take(3)
    val id = (selection as? Place.PhoneChat)?.id ?: return visible
    if (visible.any { it.id == id }) return visible
    val older = firstOrNull { it.id == id } ?: return visible
    return visible.take(2) + older
}

@Composable
internal fun Workspaces(
    state: WorkState, home: WorkspaceListState, activity: @Composable () -> Unit, settings: () -> Unit,
) {
    val work = LocalWork.current
    val live = state.phone != null && !state.busy && !state.resuming
    val paired = state.computers.filter { it.pairing == PairState.PAIRED }
    val firstOnline = paired.firstOrNull { it.endpoint in state.connected }
    val recent = if (state.phone != null) state.list.rows.phoneRecents(home.selection) else home.recent
    val chats = recent.chats
    val current = (home.selection as? Place.PhoneChat)?.id
    Column(Modifier.fillMaxSize().background(ink.sidebar)) {
        Box(Modifier.fillMaxWidth().heightIn(min = 60.dp).padding(horizontal = 8.dp), contentAlignment = Alignment.Center) {
            MapleLogo(84)
            ToolButton(Icons.Outlined.Settings, s("Settings"), Modifier.align(Alignment.CenterStart),
                enabled = state.account?.services != null, action = settings)
            if (paired.isNotEmpty()) Box(Modifier.align(Alignment.CenterEnd)) { activity() }
        }
        LazyColumn(Modifier.fillMaxWidth().weight(1f).testTag("workspaces"), state = home.scroll,
            contentPadding = PaddingValues(start = 12.dp, end = 10.dp, top = 4.dp, bottom = 36.dp)) {
            item("title") {
                ScreenTitle(s("Workspaces"), Modifier.padding(start = 8.dp, bottom = 10.dp).semantics { heading() })
                if (state.phone != null) {
                    Status(state)
                    PhoneStatus(state)
                }
            }
            item("phone") {
                val pending = recent.waiting?.takeUnless { item -> home.phoneOpen && chats.any { it.id == item.id } }
                WorkspaceHeader(s("This phone"), Icons.Outlined.Smartphone, home.phoneOpen,
                    Modifier.testTag("this-phone"), phone = true, toggle = { home.phoneOpen = !home.phoneOpen }) {
                    if (pending != null) ReviewShortcut(live, pending.title) {
                        work.dispatch(state, Intent.OpenTask(pending.id))
                    }
                    ToolButton(Icons.Outlined.Add, s("New chat"), Modifier.testTag("new-phone-chat"), live) {
                        work.dispatch(state, Intent.NewPhoneChat)
                    }
                }
            }
            if (home.phoneOpen) {
                if (state.workspace.composeDraft || chats.isEmpty()) item("compose") {
                    WorkspaceRow(s("New chat"), enabled = live, icon = Icons.Outlined.EditNote,
                        draft = state.workspace.composeDraft, modifier = Modifier.testTag("compose-phone")) {
                        work.dispatch(state, Intent.NewPhoneChat)
                    }
                }
                items(chats, key = { "chat:" + it.id }) { chat ->
                    PhoneChatRow(state, chat, chat.id == current, live, Modifier.animateItem())
                }
                if (recent.more) item("library") {
                    WorkspaceMore(s("All chats"), live, Modifier.testTag("all-phone-chats")) {
                        work.dispatch(state, Intent.AllPhoneChats)
                    }
                }
            }
            items(paired, key = { "computer:" + it.endpoint }) { peer ->
                WorkspaceDivider()
                ComputerSection(state, home, peer, firstOnline?.endpoint == peer.endpoint,
                    peer.name.isEmpty() || paired.count { it.name == peer.name } > 1, live)
            }
            item("manage") {
                WorkspaceDivider()
                TextButton({ work.dispatch(state, Intent.Computers) }, Modifier.testTag("remote-computers"), enabled = live,
                    colors = ButtonDefaults.textButtonColors(contentColor = ink.quiet)) {
                    Icon(if (paired.isEmpty()) Icons.Outlined.Computer else Icons.Outlined.Tune, null, Modifier.size(20.dp))
                    Spacer(Modifier.width(10.dp))
                    Text(s(if (paired.isEmpty()) "Remote computers" else "Manage computers"), style = label)
                }
                if (paired.isEmpty()) {
                    Spacer(Modifier.height(18.dp))
                    PhonePrivacy()
                }
            }
        }
    }
}

@Composable
private fun WorkspaceDivider() {
    HorizontalDivider(Modifier.padding(horizontal = 8.dp, vertical = 10.dp), color = ink.border)
}

private sealed interface Opening {
    data class Task(val id: String) : Opening
    data class Project(val root: String) : Opening
}

@Composable
private fun ComputerSection(
    state: WorkState, home: WorkspaceListState, peer: Peer, first: Boolean, duplicate: Boolean, live: Boolean,
) {
    val work = LocalWork.current
    val endpoint = peer.endpoint
    val space = state.workspace.hosts.firstOrNull { it.endpoint == endpoint }
    val online = endpoint in state.connected
    val expanded = home.computers[endpoint] ?: first
    val activity = state.activity.filter { it.endpoint == endpoint }
    val review = activity.firstOrNull { item ->
        item.needsReview && (!expanded || space?.projects?.any { project ->
            home.expanded(space, project) && project.tasks.any { it.id == item.task }
        } != true)
    }
    val selected = (home.selection as? Place.Task)?.takeIf { it.endpoint == endpoint }?.id
    var opening by remember(endpoint) { mutableStateOf<Opening?>(null) }
    val pending = opening.takeIf { state.busy && state.workspace.direct && state.chat == null && state.selected?.endpoint == endpoint }
    fun open(id: String) {
        if (space != null && work.dispatch(state, Intent.OpenWorkspaceTask(space.id, id))) opening = Opening.Task(id)
    }
    val title = peer.displayName() + if (duplicate) " · " + peer.suffix else ""
    WorkspaceHeader(title, Icons.Outlined.Computer, expanded, Modifier.testTag("workspace-computer"),
        toggle = { home.computers[endpoint] = !expanded }) {
        if (review != null) ReviewShortcut(live, review.title) { work.dispatch(state, Intent.OpenActivity(review.id)) }
        else Row(Modifier.padding(end = 12.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Dot(if (online) ink.green else ink.accent)
            Caption(s(if (online) "Online" else "Offline"), lines = 1)
        }
    }
    if (!expanded) return
    space?.drafts?.forEach { id ->
        val draft = s("Resume draft") + if (space.drafts.size > 1) " · " + id.take(6) else ""
        WorkspaceRow(draft, live, Modifier.testTag("workspace-draft"), icon = Icons.Outlined.EditNote,
            selected = selected == id, pending = pending == Opening.Task(id)) { open(id) }
    }
    space?.projects?.forEach { project ->
        key(project.root) {
            val folderOpen = home.expanded(space, project)
            val creating = pending == Opening.Project(project.root)
            WorkspaceHeader(project.name, Icons.Outlined.FolderOpen, folderOpen,
                Modifier.padding(start = 18.dp).testTag("workspace-project"), hint = project.root,
                toggle = { home.expand(space, project, !folderOpen) }) {
                if (creating) Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) { SmallSpinner() }
                else ToolButton(Icons.Outlined.Add, s("New task"), Modifier.testTag("workspace-new-task")
                    .semantics { stateDescription = title + " · " + project.name }, live) {
                    if (work.dispatch(state, Intent.NewWorkspaceTask(space.id, project.root))) {
                        home.expand(space, project, true)
                        opening = Opening.Project(project.root)
                    }
                }
            }
            if (folderOpen) project.tasks.forEach { task ->
                WorkspaceRow(task.title.ifEmpty { s("New task") }, live,
                    Modifier.padding(start = 18.dp).testTag("workspace-task"),
                    selected = selected == task.id, draft = task.draft,
                    kind = activity.firstOrNull { it.task == task.id }?.kind,
                    pending = pending == Opening.Task(task.id)) { open(task.id) }
            }
        }
    }
    WorkspaceMore(s(if (online) "All tasks" else "Reconnect"), live,
        Modifier.testTag("workspace-all-tasks").semantics { stateDescription = title }) {
        work.dispatch(state, Intent.Connect(endpoint))
    }
}
