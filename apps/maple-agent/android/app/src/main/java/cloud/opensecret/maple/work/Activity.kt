package cloud.opensecret.maple.work

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.HelpOutline
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import uniffi.maple_work_mobile.*

internal val ActivityKind.title get() = when (this) {
    ActivityKind.WORKING -> "Working"
    ActivityKind.PERMISSION -> "Permission requested"
    ActivityKind.QUESTION -> "Question for you"
    ActivityKind.COMPLETED -> "Turn finished"
    ActivityKind.FAILED -> "Turn failed"
}
internal val ActivityKind.icon: ImageVector get() = when (this) {
    ActivityKind.WORKING -> Icons.Outlined.GraphicEq
    ActivityKind.PERMISSION -> Icons.Outlined.PanTool
    ActivityKind.QUESTION -> Icons.AutoMirrored.Outlined.HelpOutline
    ActivityKind.COMPLETED -> Icons.Outlined.CheckCircle
    ActivityKind.FAILED -> Icons.Outlined.ErrorOutline
}

@Composable
internal fun ActivityButton(state: WorkState, open: () -> Unit) {
    val count = state.activity.count { it.unread }
    IconButton(onClick = open, enabled = !state.resuming) {
        BadgedBox(badge = {
            if (count > 0) Badge(containerColor = Maple, contentColor = androidx.compose.ui.graphics.Color.Black) { Text(count.toString()) }
        }) {
            Icon(Icons.Outlined.Notifications, s("Activity"))
        }
    }
}

@Composable
internal fun ActivitySheet(state: WorkState, close: () -> Unit) {
    val work = LocalWork.current
    WorkSheet(s("Activity"), close) {
        state.computers.filter { it.pairing == PairState.PAIRED }.forEach { peer ->
            SectionTitle(peer.displayName() + " · " + peer.suffix)
            val items = state.activity.filter { it.endpoint == peer.endpoint }
            if (items.isEmpty()) Caption(s(if (peer.endpoint in state.connected) "No active tasks" else "No live connection"))
            items.forEach { item ->
                RowAction(item.title.ifBlank { s("Task %@", item.task.takeLast(8)) },
                    item.kind.icon, s(item.kind.title), !state.busy,
                    end = { if (item.unread) Dot(ink.accent) }) {
                    if (work.dispatch(state, Intent.OpenActivity(item.id))) close()
                }
            }
        }
    }
}

@Composable
internal fun ActivityBanner(state: WorkState, modifier: Modifier = Modifier) {
    val work = LocalWork.current
    val item = state.activity.firstOrNull { it.unread && it.kind != ActivityKind.WORKING }
    var displayed by remember { mutableStateOf<ULong?>(null) }
    val seen = remember { mutableSetOf<ULong>() }
    LaunchedEffect(item?.id) {
        displayed = null
        if (item != null && seen.add(item.id)) {
            displayed = item.id
            delay(5000)
            displayed = null
        }
    }
    if (item == null || displayed != item.id || state.resuming) return
    val host = state.computers.find { it.endpoint == item.endpoint } ?: return
    Surface(
        modifier.padding(horizontal = 12.dp, vertical = 8.dp).fillMaxWidth(),
        color = ink.surface, shadowElevation = 6.dp, shape = RoundedCornerShape(20.dp),
    ) {
        Row(
            Modifier.clickable(enabled = !state.busy) {
                if (work.dispatch(state, Intent.OpenActivity(item.id))) displayed = null
            }.padding(start = 16.dp, end = 4.dp, top = 7.dp, bottom = 7.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(item.kind.icon, null, tint = ink.accent)
            Column(Modifier.weight(1f)) {
                Caption(host.displayName() + " · " + s(item.kind.title), lines = 1)
                Text(item.title, style = label, maxLines = 2)
            }
            ToolButton(Icons.Outlined.Close, s("Close")) { displayed = null }
        }
    }
}
