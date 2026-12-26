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
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

@Composable
internal fun Projects(state: WorkState, back: () -> Unit, bell: @Composable () -> Unit, forget: (Peer) -> Unit) {
    val work = LocalWork.current
    val peer = state.selected ?: return
    Column(Modifier.fillMaxSize().background(ink.sidebar)) {
        Header(up = back) {
            bell()
            MoreMenu(s("Computer options"), !state.busy) { close ->
                Choice(s("Refresh"), Icons.Outlined.Refresh) { close(); work.dispatch(state, Intent.Refresh) }
                Choice(s("Forget computer"), Icons.Outlined.LinkOff) { close(); forget(peer) }
            }
        }
        LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(9.dp)) {
            item {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Icon(Icons.Outlined.Computer, null, Modifier.size(19.dp))
                    Text(peer.displayName(), Modifier.weight(1f), style = label)
                    Caption(peer.suffix)
                    Dot(if (state.resuming) ink.quiet else ink.green)
                }
                Status(state)
            }
            state.projects.forEach { project ->
                item {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Outlined.FolderOpen, null, Modifier.size(20.dp))
                        Text(project.name, Modifier.weight(1f).padding(start = 8.dp), style = label)
                        ToolButton(Icons.Outlined.EditNote, s("New task"), enabled = project.canCreate && !state.busy) {
                            work.dispatch(state, Intent.StartTask(project.root))
                        }
                    }
                }
                items(project.tasks) { task ->
                    Surface(
                        onClick = { work.dispatch(state, Intent.OpenTask(task.id)) },
                        modifier = Modifier.fillMaxWidth(), enabled = !state.busy,
                        color = ink.surface, shape = MaterialTheme.shapes.large,
                    ) {
                        Column(Modifier.padding(16.dp)) {
                            Text(task.title, style = label)
                            if (task.working) Caption(s("Working"))
                        }
                    }
                }
            }
        }
    }
}
