package cloud.opensecret.maple.work

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.KeyboardArrowRight
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.maple_work_mobile.*

@Composable
internal fun WorkspaceHeader(
    title: String, icon: ImageVector, expanded: Boolean, modifier: Modifier, phone: Boolean = false,
    hint: String? = null, toggle: () -> Unit, end: @Composable () -> Unit,
) {
    val angle by animateFloatAsState(if (expanded) 90f else 0f, label = "Expand workspace")
    val status = s(if (expanded) "Expanded" else "Collapsed")
    val large = LocalDensity.current.fontScale > 1.35f
    val body: @Composable (Modifier) -> Unit = { width ->
        Row(modifier.then(width).heightIn(min = 48.dp).clip(RoundedCornerShape(14.dp))
            .clickable(onClick = toggle).semantics {
                heading()
                stateDescription = status
                if (hint != null) contentDescription = hint
            }.padding(horizontal = 8.dp), horizontalArrangement = Arrangement.spacedBy(9.dp),
            verticalAlignment = Alignment.CenterVertically) {
            Icon(icon, null, Modifier.size(22.dp), tint = if (phone) ink.accent else ink.quiet)
            Text(title, Modifier.weight(1f, fill = false), style = label, fontSize = 16.sp, color = ink.heading,
                maxLines = if (large) 2 else 1, overflow = TextOverflow.Ellipsis)
            Icon(Icons.AutoMirrored.Outlined.KeyboardArrowRight, null, Modifier.size(18.dp).rotate(angle), tint = ink.quiet)
        }
    }
    if (large) {
        Column(Modifier.fillMaxWidth()) {
            body(Modifier.fillMaxWidth())
            Row(Modifier.padding(start = 38.dp).fillMaxWidth(), horizontalArrangement = Arrangement.End,
                verticalAlignment = Alignment.CenterVertically) { end() }
        }
    } else {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            body(Modifier.weight(1f))
            end()
        }
    }
}

@Composable
internal fun ReviewShortcut(enabled: Boolean, title: String, action: () -> Unit) {
    Box(Modifier.heightIn(min = 48.dp).testTag("workspace-review").clip(CircleShape)
        .clickable(enabled, onClick = action).semantics { stateDescription = title },
        contentAlignment = Alignment.Center) {
        ReviewBadge()
    }
}

@Composable
private fun ReviewBadge() {
    Row(Modifier.background(ink.iconTile, CircleShape).padding(horizontal = 9.dp, vertical = 5.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        Icon(Icons.Outlined.PanTool, null, Modifier.size(14.dp), tint = ink.accent)
        Text(s("Review"), style = small, color = ink.accent, maxLines = 1)
    }
}

@Composable
internal fun WorkspaceRow(
    title: String, enabled: Boolean, modifier: Modifier = Modifier,
    icon: ImageVector = Icons.Outlined.ChatBubbleOutline,
    selected: Boolean = false, draft: Boolean = false, kind: ActivityKind? = null,
    pending: Boolean = false, longPress: (() -> Unit)? = null, action: () -> Unit,
) {
    val large = LocalDensity.current.fontScale > 1.35f
    val review = kind == ActivityKind.QUESTION || kind == ActivityKind.PERMISSION
    val status: @Composable () -> Unit = {
        if (draft) Text(s("Draft"), style = small, color = ink.accent)
        when {
            pending -> SmallSpinner()
            review -> ReviewBadge()
            kind != null -> Icon(kind.icon, s(kind.title), Modifier.size(17.dp), tint = when (kind) {
                ActivityKind.COMPLETED -> ink.green
                ActivityKind.FAILED, ActivityKind.WORKING -> ink.accent
                else -> ink.quiet
            })
        }
    }
    val click = if (longPress == null) Modifier.clickable(enabled, onClick = action)
    else Modifier.combinedClickable(enabled = enabled, onClick = action, onLongClick = longPress,
        onLongClickLabel = s("Delete"))
    Column(modifier.fillMaxWidth().padding(start = 14.dp, end = 4.dp)
        .clip(RoundedCornerShape(15.dp)).background(if (selected) ink.bubble else Color.Transparent)
        .then(click).semantics { this.selected = selected }.padding(horizontal = 12.dp)) {
        Row(Modifier.heightIn(min = 48.dp).fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Icon(icon, null, Modifier.size(17.dp), tint = ink.quiet)
            Text(title, Modifier.weight(1f).padding(vertical = 6.dp), style = MaterialTheme.typography.bodyMedium,
                color = ink.text, maxLines = if (large) 2 else 1, overflow = TextOverflow.Ellipsis)
            if (!large) status()
        }
        if (large && (draft || pending || kind != null)) {
            Row(Modifier.padding(start = 27.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)) { status() }
        }
    }
}

@Composable
internal fun WorkspaceMore(title: String, enabled: Boolean, modifier: Modifier, action: () -> Unit) {
    Row(modifier.fillMaxWidth().heightIn(min = 48.dp).clip(RoundedCornerShape(14.dp))
        .clickable(enabled, onClick = action).padding(start = 53.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(title, style = label, fontSize = 14.sp, color = ink.quiet)
        Icon(Icons.AutoMirrored.Outlined.KeyboardArrowRight, null, Modifier.size(17.dp), tint = ink.quiet)
    }
}
