package cloud.opensecret.maple.work

import androidx.compose.animation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.VolumeUp
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import uniffi.maple_work_mobile.*

/** Use the lower edge as a stable anchor. New replies and growth of the
 * last line follow naturally. Once scrolled up, LazyColumn keeps the
 * visible row key, without scrollToItem on every token or keyboard frame. */
@Composable
internal fun Transcript(frame: Screen, state: WorkState, chat: Chat, voice: Voice, modifier: Modifier) {
    val live = chat.history == null
    val rows = frame.rows
    val phase = frame.phase(chat)
    val work = LocalWork.current
    val scope = rememberCoroutineScope()
    val page = if (live) null else rows.firstOrNull()?.id
    val list = remember(live, page) { LazyListState() }
    val away by remember(list) { derivedStateOf { list.canScrollBackward } }
    var opened by remember(list) { mutableStateOf(emptySet<String>()) }
    var anchor by remember(list) { mutableStateOf<Pair<String, Int>?>(null) }
    val entries = remember(frame.entries, opened) {
        if (opened.isEmpty()) frame.entries else buildList {
            // Expand lazily rather than laying out a long tool trace in
            // one cell. Keep the summary visible when opening its details.
            for (entry in frame.entries) {
                add(entry)
                if (entry.steps && entry.key in opened) {
                    for (index in entry.first until entry.end) {
                        val row = rows[index]
                        add(TurnEntry("detail/" + row.id + "/" + row.offset, index, index + 1, false))
                    }
                }
            }
        }
    }
    val visible = if (live) entries.asReversed() else entries
    LaunchedEffect(frame.outgoing?.ticket) {
        if (live && frame.outgoing != null) list.scrollToItem(0)
    }
    Box(modifier) {
        LazyColumn(
            Modifier.fillMaxSize().testTag("transcript"), state = list, reverseLayout = live,
            contentPadding = PaddingValues(horizontal = 18.dp, vertical = 6.dp),
        ) {
            if (live) item(key = "edge") {
                Column(Modifier.fillMaxWidth()) {
                    if (phase == Phase.SENDING && frame.outgoing != null) {
                        PendingMessage(frame.outgoing)
                        TurnProgress(phase)
                    } else if (phase != Phase.RESTING && phase != Phase.WRITING && entries.lastOrNull()?.steps != true) {
                        Spacer(Modifier.height(7.dp))
                        TurnProgress(phase)
                    }
                    Spacer(Modifier.height(4.dp))
                }
            }
            items(visible, key = { it.key }, contentType = { if (it.steps) "group" else rows[it.first].kind }) { entry ->
                if (entry.steps) {
                    val next = entry.end
                    val active = phase != Phase.SENDING &&
                        (next == rows.size || phase == Phase.WRITING && rows[next].id == rows.last().id)
                    val expanded = entry.key in opened
                    StepHeader(rows.subList(entry.first, next), expanded, if (active) phase else Phase.RESTING) {
                        val layout = list.layoutInfo
                        val header = layout.visibleItemsInfo.firstOrNull { it.key == entry.key }
                        opened = if (expanded) opened - entry.key else opened + entry.key
                        if (live && header != null) {
                            val length = next - entry.first
                            // Offsets are measured from the bottom. If a
                            // group was near the composer, make room below
                            // its heading for the first few actions.
                            val reveal = minOf(layout.viewportEndOffset / 2, header.size * minOf(4, length))
                            val offset = if (expanded) header.offset else maxOf(header.offset, reveal)
                            anchor = entry.key to offset
                        }
                    }
                } else {
                    val row = rows[entry.first]
                    val writing = phase == Phase.WRITING && row.id == rows.last().id
                    val afterSteps = entry.first > 0 && rows[entry.first - 1].foldable
                    val gap = when {
                        row.offset > 0u || row.foldable -> 0.dp
                        row.kind == RowKind.USER -> 19.dp
                        afterSteps -> 5.dp
                        else -> 12.dp
                    }
                    Column(Modifier.fillMaxWidth().padding(top = gap)) {
                        if (writing && !afterSteps && row.offset == 0uL) {
                            TurnProgress(phase)
                            Spacer(Modifier.height(8.dp))
                        }
                        TranscriptLine(row, rows, state, writing, voice)
                    }
                }
            }
            if (live && chat.earlier) item(key = "earlier") {
                Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                    OutlinedButton({ work.dispatch(state, Intent.Earlier) }, enabled = !state.busy) {
                        Text(s("Earlier messages"))
                    }
                }
            }
        }
        // Request only after composition installed the expanded data set.
        // Earlier requests can be clamped against the old item count.
        anchor?.let { (key, offset) ->
            val index = visible.indexOfFirst { it.key == key }
            SideEffect {
                if (index >= 0) list.requestScrollToItem(index + 1, -offset)
                anchor = null
            }
        }
        AnimatedVisibility(visible = live && away, modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 10.dp),
            enter = fadeIn() + scaleIn(initialScale = .9f), exit = fadeOut()) {
            Surface(shape = CircleShape, color = ink.surface, shadowElevation = 5.dp) {
                ToolButton(Icons.Outlined.ArrowDownward, s("Latest message"), Modifier.testTag("latest")) {
                    scope.launch { list.animateScrollToItem(0) }
                }
            }
        }
    }
}

@Composable
private fun PendingMessage(message: Outgoing) {
    Column(Modifier.fillMaxWidth().testTag("outgoing-message").padding(top = 15.dp, bottom = 8.dp),
        horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(5.dp)) {
        if (message.text.isNotEmpty()) Bubble(message.text)
        message.files.forEach { file ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Outlined.AttachFile, null, Modifier.size(16.dp), tint = ink.quiet)
                Caption(file.name, lines = 1)
            }
        }
    }
}

@Composable
private fun Bubble(text: String, first: Boolean = true, more: Boolean = false) {
    Surface(Modifier.padding(start = 28.dp), color = ink.bubble, contentColor = ink.heading,
        shape = RoundedCornerShape(
            topStart = if (first) 19.dp else 4.dp, topEnd = if (first) 19.dp else 4.dp,
            bottomStart = if (more) 4.dp else 19.dp, bottomEnd = if (more) 4.dp else 19.dp,
        )) {
        SelectionContainer {
            Text(text, Modifier.padding(start = 15.dp, end = 15.dp, top = if (first) 11.dp else 0.dp,
                bottom = if (more) 0.dp else 11.dp))
        }
    }
}

@Composable
private fun TranscriptLine(
    row: TranscriptRow, rows: List<TranscriptRow>, state: WorkState, writing: Boolean, voice: Voice,
) {
    val user = row.kind == RowKind.USER
    val first = row.offset == 0uL
    Column(Modifier.fillMaxWidth(), horizontalAlignment = if (user) Alignment.End else Alignment.Start) {
        when (row.kind) {
            RowKind.USER -> if (row.text.isNotEmpty()) Bubble(row.displayed(), first, row.more)
            RowKind.ASSISTANT -> RichReply(row, rows, state)
            RowKind.THINKING, RowKind.TOOL -> ActionLine(row, state)
            RowKind.STOPPED -> Caption(s("Stopped by user"))
            RowKind.CANCELLED -> Caption(s("Request cancelled"))
            RowKind.ERROR, RowKind.NOTICE -> Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val error = row.kind == RowKind.ERROR
                if (first) Icon(if (error) Icons.Outlined.WarningAmber else Icons.Outlined.Info, null, Modifier.size(19.dp),
                    tint = if (error) MaterialTheme.colorScheme.error else ink.quiet)
                Column {
                    row.title?.let { Text(it, style = label) }
                    if (row.text.isNotEmpty()) SelectionContainer { Text(row.displayed(), style = MaterialTheme.typography.bodyMedium) }
                }
            }
        }
        if (!writing && !row.more && (row.kind == RowKind.ASSISTANT || user && !first)) {
            Row {
                val fullText = {
                    rows.asSequence().filter { it.id == row.id && it.kind == row.kind }.joinToString("") { it.text }
                }
                CopyAction(s(if (user) "Copy message" else "Copy reply"), Modifier.testTag("copy-reply"), fullText)
                if (!user && LocalCatalog.current?.speech == true && !row.shortened) {
                    val prefs = LocalPreferences.current
                    val playing = voice.row == row.id
                    ToolButton(if (playing) Icons.Outlined.Stop else Icons.AutoMirrored.Outlined.VolumeUp,
                        s(if (playing) "Stop reading" else "Read aloud"), Modifier.testTag("read-aloud"),
                        enabled = !voice.dictating && !state.resuming, tinted = playing) {
                        if (playing) voice.stop() else voice.speak(row.id, prefs, fullText)
                    }
                }
            }
        }
        row.files.forEach { FileChip(it, row.id, state) }
        RowOutput(row, state)
    }
}

@Composable
internal fun RowOutput(row: TranscriptRow, state: WorkState) {
    val work = LocalWork.current
    if (row.expandable) {
        TextButton({ work.dispatch(state, Intent.ExpandRow(row.id)) }, Modifier.testTag("expand-output"), enabled = !state.busy) {
            Text(s("View full output"))
        }
    } else if (row.shortened) Caption(s("Shortened by the host"))
}

@Composable
internal fun FileChip(file: FileReference, row: String, state: WorkState) {
    val work = LocalWork.current
    Surface(onClick = {
        val chat = state.chat
        if (state.phone != null && chat != null) work.dispatch(state, Intent.OpenPhoneFile(chat.id, file.key))
        else work.dispatch(state, Intent.OpenFile(row, file))
    }, enabled = !state.busy,
        modifier = Modifier.padding(vertical = 4.dp).testTag("open-file"), shape = RoundedCornerShape(16.dp), color = ink.sidebar) {
        Row(Modifier.heightIn(min = 52.dp).padding(horizontal = 13.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Icon(if (file.mime?.startsWith("image/") == true) Icons.Outlined.Image else Icons.Outlined.Description,
                null, Modifier.size(21.dp), tint = ink.quiet)
            Column(Modifier.weight(1f, fill = false)) {
                Text(file.name, style = label, maxLines = 2, overflow = TextOverflow.Ellipsis)
                file.size?.let { Caption(LocalStrings.current.fileSize(it.toLong())) }
            }
            Icon(Icons.Outlined.ChevronRight, null, Modifier.size(17.dp), tint = ink.quiet)
        }
    }
}
