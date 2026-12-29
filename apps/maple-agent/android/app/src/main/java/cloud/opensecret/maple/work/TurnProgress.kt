package cloud.opensecret.maple.work

import androidx.compose.animation.core.*
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.geometry.*
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.maple_work_mobile.*

/** Each range points to the original rows. Only rebuild the part of the
 * layout touched by a splice and its boundary with an existing group. */
internal data class TurnEntry(val key: String, val first: Int, val end: Int, val steps: Boolean) {
    companion object {
        fun update(before: List<TurnEntry>, rows: List<TranscriptRow>, start: Int): List<TurnEntry> {
            val next = ArrayList<TurnEntry>(before.size + 1)
            next.addAll(before)
            while (next.isNotEmpty() && next.last().end > start) next.removeAt(next.lastIndex)
            val previous = next.lastOrNull()
            if (previous?.steps == true && rows.getOrNull(previous.end)?.foldable == true) next.removeAt(next.lastIndex)
            var index = next.lastOrNull()?.end ?: 0
            while (index < rows.size) {
                val row = rows[index]
                val steps = row.foldable
                var end = index + 1
                if (steps) while (end < rows.size && rows[end].foldable) end++
                next.add(TurnEntry("${row.id}/${row.offset}", index, end, steps))
                index = end
            }
            return next
        }
    }
}

internal val TranscriptRow.foldable: Boolean
    get() = files.isEmpty() && (kind == RowKind.TOOL || kind == RowKind.THINKING) && when (status) {
        null, "completed", "running", "in_progress" -> true
        "failed" -> kind == RowKind.TOOL
        else -> false
    }

internal enum class Phase(val title: String) {
    RESTING("Worked"), SENDING("Sending…"), WORKING("Maple is working"),
    WRITING("Maple is writing"), WAITING("Waiting for you")
}

internal fun Screen.phase(chat: Chat): Phase {
    if (chat.history != null) return Phase.RESTING
    if (chat.review != null) return Phase.WAITING
    if (outgoing != null) {
        if (outgoing.previousUser == rows.lastOrNull { it.kind == RowKind.USER }?.id) return Phase.SENDING
    } else if (chat.run == null) return Phase.RESTING
    return if (rows.lastOrNull()?.kind == RowKind.ASSISTANT) Phase.WRITING else Phase.WORKING
}

private val stroke = intArrayOf(
    4, -2, -2, -2, 8,
    3, 5, -2, 7, 9,
    2, -1, 6, -1, 10,
    1, -1, -1, -1, 11,
    0, -1, -1, -1, 12,
)

@Composable
internal fun TurnProgress(phase: Phase) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
        // Read the clock only in draw, so it never recomposes the transcript.
        val active = phase != Phase.RESTING && phase != Phase.WAITING
        val sweep = if (active) {
            rememberInfiniteTransition(label = "Maple").animateFloat(-1.5f, 18f,
                infiniteRepeatable(tween(2600, easing = LinearEasing)), label = "Mark")
        } else null
        val color = if (phase == Phase.WAITING) ink.accent else ink.quiet
        Canvas(Modifier.size(17.dp)) {
            val unit = size.width / 19f
            val head = sweep?.value ?: -2f
            for ((index, slot) in stroke.withIndex()) {
                if (slot == -2) continue
                val weight = (1 - kotlin.math.abs(slot - head) / 1.5f).coerceAtLeast(0f)
                val inset = if (slot < 0) 0f else unit * .9f * weight * weight * (3f - 2f * weight)
                val side = 3 * unit - 2 * inset
                drawRoundRect(color, Offset(index % 5 * 4 * unit + inset, index / 5 * 4 * unit + inset),
                    Size(side, side), CornerRadius(unit / 2))
            }
        }
        Text(s(phase.title), style = label, fontSize = 14.sp, color = ink.quiet)
    }
}

@Composable
private fun TranscriptRow.step(): Pair<ImageVector, String> {
    val name = title?.take(40)?.takeWhile { it != ':' && !it.isWhitespace() }?.lowercase()
    val (icon, fallback) = if (kind == RowKind.THINKING) Icons.Outlined.Psychology to "Thinking" else when (name) {
        "read", "read_file" -> Icons.Outlined.Description to "Read file"
        "write", "edit", "apply_patch", "write_file" -> Icons.Outlined.Edit to "Edit file"
        "bash", "shell", "terminal" -> Icons.Outlined.Terminal to "Run command"
        "find", "grep", "ls", "search" -> Icons.Outlined.Search to "Find files"
        "python" -> Icons.Outlined.Code to "Run Python"
        "web_search", "web_fetch" -> Icons.Outlined.Language to "Web search"
        "open_url", "open_urls" -> Icons.Outlined.Language to "Open web link"
        "subagent", "agent" -> Icons.Outlined.People to "Agent"
        else -> Icons.Outlined.Build to "Tool"
    }
    return icon to (summary?.takeIf { it.isNotBlank() } ?: s(fallback))
}

@Composable
internal fun StepHeader(steps: List<TranscriptRow>, expanded: Boolean, phase: Phase, change: () -> Unit) {
    val latest = steps.lastOrNull { !it.summary.isNullOrBlank() } ?: steps.last()
    val (icon, title) = latest.step()
    val angle by animateFloatAsState(if (expanded) 90f else 0f, tween(160), label = "Show steps")
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).clickable(onClick = change)
        .testTag("turn-steps").padding(vertical = 7.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        TurnProgress(phase)
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Icon(Icons.Outlined.ChevronRight, null, Modifier.size(17.dp).rotate(angle), tint = ink.quiet)
            Text(if (steps.size == 1) s("1 step") else s("%lld steps", steps.size),
                style = small, color = ink.quiet, maxLines = 1)
            if (!expanded) {
                Icon(icon, null, Modifier.size(15.dp), tint = ink.quiet)
                Text(title, Modifier.weight(1f), style = small, color = ink.quiet,
                    maxLines = if (LocalDensity.current.fontScale > 1.3f) 3 else 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

@Composable
internal fun ActionLine(row: TranscriptRow, state: WorkState) {
    val work = LocalWork.current
    val (icon, description) = row.step()
    Row(Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).clickable(enabled = !state.busy) {
        work.dispatch(state, Intent.ToolDetail(row.id))
    }.testTag("step-details").heightIn(min = 48.dp).padding(vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
        Icon(icon, null, Modifier.size(17.dp), tint = ink.quiet)
        Column(Modifier.weight(1f)) {
            Text(description, style = MaterialTheme.typography.bodyMedium)
            row.status?.takeUnless { it == "completed" }?.let {
                Text(actionStatus(it), style = small, color = if (it == "failed") MaterialTheme.colorScheme.error else ink.quiet)
            }
        }
        Icon(Icons.Outlined.ChevronRight, null, Modifier.size(16.dp), tint = ink.quiet)
    }
}
