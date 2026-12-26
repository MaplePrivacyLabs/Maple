package cloud.opensecret.maple.work

import androidx.compose.animation.core.*
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material.icons.automirrored.outlined.PlaylistAdd
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.maple_work_mobile.*

@Composable
internal fun Conversation(
    frame: Screen, state: WorkState, chat: Chat, reconnecting: Boolean,
    back: () -> Unit, bell: @Composable () -> Unit, settings: () -> Unit,
) {
    val phone = state.phone != null
    val first = chat.history == null && !chat.earlier && chat.run == null && chat.review == null &&
        (phone || chat.canSend) && frame.rows.isEmpty() && frame.outgoing == null
    val voice = rememberVoice(state, chat)
    val center by animateFloatAsState(if (first) 1f else 0f, tween(250, easing = FastOutSlowInEasing), label = "New task")
    var reviewId by remember { mutableStateOf<String?>(null) }
    var queue by remember { mutableStateOf(false) }

    BoxWithConstraints(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
        val height = maxHeight
        val tiny = height < 180.dp
        val large = LocalDensity.current.fontScale > 1.35f
        val welcome = height >= 360.dp && !large && state.issue == null && state.phone?.notice == null &&
            chat.attachments.isEmpty() && !voice.dictating
        Column(Modifier.widthIn(max = 780.dp).fillMaxSize()) {
            if (!tiny) {
                if (phone) PhoneHeader(state, chat, first, back, bell, settings)
                else ConversationHeader(state, chat, first, reconnecting, back, bell)
            }
            Box(Modifier.fillMaxWidth().weight(1f)) {
                if (first) {
                    Column(Modifier.fillMaxWidth().align(Alignment.BottomCenter).padding(horizontal = 22.dp),
                        horizontalAlignment = Alignment.CenterHorizontally) {
                        if (welcome) Text(s(if (phone) "Ask Maple anything…" else "Work on anything…"), Modifier.semantics { heading() }
                            .padding(bottom = if (height >= 520.dp) 37.dp else 16.dp),
                            fontFamily = Display, color = ink.display, fontSize = 33.sp, lineHeight = 38.sp,
                            textAlign = TextAlign.Center)
                        if (!phone && height >= 280.dp && !voice.dictating) {
                            Row(Modifier.fillMaxWidth().padding(bottom = 10.dp), verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                                Icon(Icons.Outlined.FolderOpen, null, Modifier.size(18.dp))
                                Text(chat.project, style = label, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }
                } else key(chat.rowsEpoch) {
                    Transcript(frame, state, chat, voice, Modifier.fillMaxSize())
                }
            }
            Column(Modifier.fillMaxWidth().heightIn(max = if (tiny) height else height * .72f)
                .verticalScroll(rememberScrollState(), reverseScrolling = true)
                .padding(horizontal = 12.dp, vertical = if (tiny) 1.dp else 6.dp)) {
                Status(state)
                if (phone) PhoneStatus(state, chat, tiny)
                VoiceBar(voice)
                if (chat.history != null) History(state, chat.history!!)
                else {
                    if (!phone && (!tiny || !chat.canSend)) TaskStrip(state, chat) { queue = true }
                    if ((phone || chat.canSend) && chat.review == null) {
                        Composer(state, chat, first, frame.outgoing != null, height, voice)
                    } else {
                        chat.review?.let { review ->
                            Primary(s("Review request"), Modifier.testTag("review-request"), enabled = !state.busy) {
                                reviewId = review.id
                            }
                        }
                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                            if (!phone) TaskMode(state, chat)
                            Spacer(Modifier.weight(1f))
                            chat.run?.let { StopRun(state, it) }
                        }
                    }
                }
            }
            if (center > 0f && !tiny) Box(Modifier.weight(center * 1.08f).fillMaxWidth()) {
                if (first && welcome && height > 440.dp && phone) {
                    PhoneWelcome(state, Modifier.align(Alignment.TopCenter).padding(top = 12.dp))
                } else if (first && welcome && height > 440.dp) Row(
                    Modifier.align(Alignment.TopCenter).padding(top = 11.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(Icons.Outlined.Lock, null, Modifier.size(14.dp), tint = ink.quiet)
                    Caption(s("Encrypted and private at every step"), lines = 1)
                }
            }
        }
        if ((tiny || phone) && reconnecting) {
            val status = s("Reconnecting…")
            LinearProgressIndicator(Modifier.fillMaxWidth().semantics { contentDescription = status })
        }
    }
    LaunchedEffect(chat.review?.id) {
        if (reviewId != chat.review?.id) reviewId = null
    }
    chat.review?.takeIf { it.id == reviewId }?.let { review ->
        key(review.id) { ReviewPage(state, chat, review) { reviewId = null } }
    }
    if (queue || chat.editing != null) QueuePage(state, chat) { queue = false }
}

@Composable
private fun ConversationHeader(
    state: WorkState, chat: Chat, first: Boolean, reconnecting: Boolean,
    back: () -> Unit, bell: @Composable () -> Unit,
) {
    val work = LocalWork.current
    val title = chat.title.takeUnless { it.isBlank() || first && it == "New task" } ?: s("New task")
    Row(Modifier.fillMaxWidth().heightIn(min = 58.dp).padding(horizontal = 6.dp), verticalAlignment = Alignment.CenterVertically) {
        ToolButton(Icons.AutoMirrored.Outlined.ArrowBack, s("Back"), action = back)
        Column(Modifier.weight(1f).heightIn(min = 48.dp).clip(RoundedCornerShape(14.dp))
            .testTag("task-details").clickable(enabled = !state.busy, onClickLabel = s("Task details")) {
                work.dispatch(state, Intent.Inspect)
            }.padding(horizontal = 8.dp), horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(title, Modifier.weight(1f, fill = false), style = label, color = ink.heading,
                    maxLines = 1, overflow = TextOverflow.Ellipsis)
                Icon(Icons.Outlined.ExpandMore, null, Modifier.size(16.dp), tint = ink.quiet)
            }
            if (reconnecting) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    Icon(Icons.Outlined.Sync, null, Modifier.size(13.dp), tint = ink.accent)
                    Text(s("Reconnecting…"), style = small, color = ink.accent, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            } else state.selected?.let { Caption(it.name, lines = 1) }
        }
        bell()
    }
}

@Composable
private fun TaskStrip(state: WorkState, chat: Chat, queue: () -> Unit) {
    val work = LocalWork.current
    if (!chat.compacting && chat.agents.isNullOrEmpty() && chat.aside == null && chat.queued.isEmpty()) return
    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp)) {
        if (chat.compacting) {
            SmallSpinner()
            Caption(s("Compacting…"))
        }
        chat.agents?.takeIf { it.isNotEmpty() }?.let { agents ->
            TextButton({ work.dispatch(state, Intent.Agents) }, Modifier.testTag("show-agents"), enabled = !state.busy) {
                Icon(Icons.Outlined.People, null, Modifier.size(19.dp))
                Text(s("%lld running", agents.size), Modifier.padding(start = 5.dp))
            }
        }
        if (chat.aside != null) {
            TextButton({ work.dispatch(state, Intent.Ask("")) }, Modifier.testTag("reopen-aside"), enabled = !state.busy) {
                Icon(if (chat.aside == AnswerState.STREAMING) Icons.Outlined.MoreHoriz else Icons.Outlined.Forum,
                    null, Modifier.size(19.dp))
                Text(s("Side question"), Modifier.padding(start = 5.dp))
            }
        }
        if (chat.queued.isNotEmpty()) TextButton(queue, Modifier.testTag("queued"), enabled = !state.busy) {
            Icon(Icons.AutoMirrored.Outlined.PlaylistAdd, s("Queued messages"))
            Text(chat.queued.size.toString(), Modifier.padding(start = 5.dp))
        }
    }
}

@Composable
private fun History(state: WorkState, history: HistoryPosition) {
    val work = LocalWork.current
    FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
        TextButton({ work.dispatch(state, Intent.Earlier) }, enabled = history.older && !state.busy) { Text(s("Older")) }
        OutlinedButton({ work.dispatch(state, Intent.BackToLive) }, enabled = !state.busy) { Text(s("Back to task")) }
        TextButton({ work.dispatch(state, Intent.Newer) }, enabled = history.newer && !state.busy) { Text(s("Newer")) }
    }
}
