package cloud.opensecret.maple.work

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.PlaylistAdd
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.*
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

@Composable
internal fun TaskMode(state: WorkState, chat: Chat, compact: Boolean = false) {
    val revision = chat.settingsRevision ?: return
    val work = LocalWork.current
    var menu by remember { mutableStateOf(false) }
    var confirm by remember(revision) { mutableStateOf(false) }
    val name = s(chat.mode.message())
    val color = if (chat.mode == Access.FULL_ACCESS) ink.accent else ink.quiet
    Box {
        Row(Modifier.defaultMinSize(48.dp, 48.dp).clip(CircleShape).clickable(enabled = !state.busy) { menu = true }
            .testTag("task-mode").padding(horizontal = 7.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterHorizontally)) {
            val icon = when (chat.mode) {
                Access.READ_ONLY -> Icons.Outlined.Visibility
                Access.AUTO -> Icons.Outlined.Shield
                Access.FULL_ACCESS -> Icons.Outlined.LockOpen
            }
            Icon(icon, if (compact) name else null, Modifier.size(17.dp), tint = color)
            if (!compact) Text(name, style = small, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        DropdownMenu(menu, { menu = false }) {
            Access.entries.forEach { mode ->
                Choice(s(mode.message()), checked = mode == chat.mode, enabled = !state.busy) {
                    menu = false
                    if (mode == Access.FULL_ACCESS) confirm = true
                    else work.dispatch(state, Intent.SetAccess(mode, revision, false))
                }
            }
        }
    }
    if (confirm && !state.resuming) {
        Confirm(s("Use full access?"),
            s("This agent can act on the computer without asking, including making changes outside this project."),
            s("Use full access"), { confirm = false }, danger = true) {
            confirm = false
            work.dispatch(state, Intent.SetAccess(Access.FULL_ACCESS, revision, true))
        }
    }
}

@Composable
internal fun StopRun(state: WorkState, run: String) {
    val work = LocalWork.current
    IconButton({ work.dispatch(state, Intent.Stop(run)) }, Modifier.testTag("stop-run"), enabled = !state.busy) {
        Box(Modifier.size(35.dp).background(ink.heading, CircleShape), contentAlignment = Alignment.Center) {
            Icon(Icons.Outlined.Stop, s("Stop"), Modifier.size(20.dp), tint = ink.paper)
        }
    }
}

@Composable
private fun SendButton(enabled: Boolean, send: () -> Unit) {
    IconButton(send, Modifier.testTag("send"), enabled) {
        Box(Modifier.size(35.dp).background(if (enabled) Maple else ink.bubble, CircleShape),
            contentAlignment = Alignment.Center) {
            Icon(Icons.Outlined.ArrowUpward, s("Send"), Modifier.size(21.dp),
                tint = if (enabled) Color(0xFF201D1D) else ink.quiet)
        }
    }
}

@Composable
private fun ModelButton(state: WorkState, chat: Chat, modifier: Modifier) {
    val work = LocalWork.current
    val model = chat.nextModel ?: chat.model
    if (state.phone != null && model == null) {
        Row(modifier.heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (state.phone?.notice == null) {
                SmallSpinner()
                Caption(s("Loading models…"), lines = 1)
            }
        }
        return
    }
    Row(modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(12.dp))
        .clickable(enabled = !state.busy && chat.canChooseModel) { work.dispatch(state, Intent.ChooseModel(null)) }
        .testTag("next-model").padding(horizontal = 3.dp), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp)) {
        if (chat.nextModel != null) Icon(Icons.Outlined.ChangeCircle, null, Modifier.size(16.dp), tint = ink.accent)
        Text(modelName(model), Modifier.weight(1f, fill = false), color = ink.quiet, style = small,
            maxLines = 1, overflow = TextOverflow.Ellipsis)
        if (chat.canChooseModel) Icon(Icons.Outlined.ExpandMore, null, Modifier.size(16.dp), tint = ink.quiet)
    }
}

@Composable
private fun DeliveryActions(
    state: WorkState, chat: Chat, text: String, content: Boolean, enabled: Boolean,
    pending: Boolean, send: (Delivery) -> Unit,
) {
    val run = chat.run
    if (run != null) {
        if (content && state.phone == null) {
            val aside = text.trimStart().let { it.startsWith("/btw") && (it.length == 4 || it[4].isWhitespace()) }
            TextButton({ send(if (aside) Delivery.Send else Delivery.Steer(run)) }, enabled = enabled,
                modifier = Modifier.testTag(if (aside) "ask-command" else "steer"),
                contentPadding = PaddingValues(horizontal = 12.dp),
                colors = ButtonDefaults.textButtonColors(containerColor = Maple, contentColor = Color(0xFF201D1D),
                    disabledContainerColor = ink.bubble)) {
                Text(s(if (aside) "Ask" else "Steer"), style = label, maxLines = 1)
            }
            if (!aside) ToolButton(Icons.AutoMirrored.Outlined.PlaylistAdd, s("Queue"), Modifier.testTag("queue-message"), enabled) {
                send(Delivery.Queue(run))
            }
        }
        StopRun(state, run)
    } else if (pending) {
        Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) { SmallSpinner() }
    } else if (content || LocalCatalog.current?.transcription != true) {
        SendButton(enabled) { send(Delivery.Send) }
    }
}

@Composable
internal fun Composer(
    state: WorkState, chat: Chat, first: Boolean, pending: Boolean, height: Dp, voice: Voice,
) {
    val work = LocalWork.current
    val focus = LocalFocusManager.current
    val requester = remember { FocusRequester() }
    var focused by remember { mutableStateOf(false) }
    var draft by remember(chat.editor) { mutableStateOf(work.input(chat)) }
    val text = draft.text
    val hasContent = !pending && (text.isNotBlank() || chat.attachments.isNotEmpty())
    val preparing = work.imports.preparing == chat.draftScope
    val ready = !state.busy && !pending && !preparing && !voice.dictating && !state.resuming
    val phone = state.phone != null
    val canSend = chat.canSend && hasContent && ready && chat.attachments.all { it.phase == UploadPhase.READY }
    fun edit(value: TextFieldValue) {
        if (pending || state.resuming) return
        work.edit(chat.editor, value)
        draft = value
    }
    fun submit(delivery: Delivery) {
        if (canSend && work.dispatch(state, Intent.Submit(text, delivery))) focus.clearFocus()
    }
    val hint = s(when {
        phone -> "Message Maple…"
        first -> "Ask Maple to work in this folder…"
        chat.run == null -> "Reply to Maple…"
        else -> "Send a follow-up…"
    })
    val outside = RoundedCornerShape(25.dp)
    val inside = RoundedCornerShape(20.dp)
    Surface(Modifier.fillMaxWidth(), shape = outside, shadowElevation = 3.dp, color = ink.tray,
        border = BorderStroke(1.dp, ink.border)) {
        BoxWithConstraints(Modifier.padding(5.dp).fillMaxWidth().clip(inside).background(ink.input)
            .border(1.dp, if (focused) ink.accent.copy(alpha = .68f) else ink.border, inside)) {
            val large = LocalDensity.current.fontScale > 1.22f
            val narrow = maxWidth < 355.dp || large
            val iconOnly = maxWidth < 340.dp
            val inline = height < 166.dp && maxWidth >= 480.dp && !voice.dictating
            val stack = large && !inline && height >= 320.dp
            val midTurn = !phone && chat.run != null && hasContent
            val showMic = if (phone) !hasContent && !pending && chat.run == null else !midTurn || !narrow
            val lines = when {
                height < 250.dp -> 1
                height < 400.dp || large -> 3
                else -> 6
            }
            Column(Modifier.fillMaxWidth()) {
                if (!pending && chat.attachments.isNotEmpty()) AttachmentTray(chat, state)
                if (!pending) state.phone?.documents?.filter { it.pending }?.takeIf { it.isNotEmpty() }?.let {
                    PhoneFileTray(state, chat, it)
                }
                if (voice.dictating) DictationBar(voice) { inserted ->
                    if (work.frames.value.state?.chat?.editor == chat.editor) {
                        val value = draft.text + (if (draft.text.lastOrNull()?.isWhitespace() == false) " " else "") + inserted
                        edit(TextFieldValue(value, TextRange(value.length)))
                        requester.requestFocus()
                    }
                }
                if (stack) {
                    Row(Modifier.padding(horizontal = 9.dp), verticalAlignment = Alignment.CenterVertically) {
                        ModelButton(state, chat, Modifier.weight(1f))
                        if (!phone) TaskMode(state, chat, compact = iconOnly)
                    }
                }
                // Measure the same field above or beside the actions. This
                // avoids recreating the IME connection on a landscape resize.
                Layout(content = {
                    BasicTextField(
                        value = if (pending) TextFieldValue() else draft,
                        onValueChange = { edit(it) }, enabled = !pending && !state.resuming,
                        modifier = Modifier.fillMaxWidth().testTag("composer").focusRequester(requester)
                            .onFocusChanged { focused = it.isFocused }
                            .heightIn(min = 48.dp).padding(horizontal = 15.dp, vertical = 12.dp),
                        textStyle = MaterialTheme.typography.bodyLarge.copy(color = ink.heading),
                        cursorBrush = SolidColor(ink.accent), maxLines = lines,
                        decorationBox = { input ->
                            Box(contentAlignment = Alignment.CenterStart) {
                                if (pending || text.isEmpty()) Text(hint, color = ink.quiet, maxLines = lines,
                                    overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyLarge)
                                input()
                            }
                        },
                    )
                    Row(Modifier.padding(horizontal = 3.dp, vertical = 1.dp), verticalAlignment = Alignment.CenterVertically) {
                        if (!phone) AttachmentMenu(state, chat, !state.busy && !pending && !voice.dictating)
                        else AttachmentMenu(state, chat, ready && chat.canSend && work.imports.preparing == null, phone = true)
                        if (!stack && !midTurn && !inline) ModelButton(state, chat, Modifier.weight(1f))
                        else if (!inline) Spacer(Modifier.weight(1f))
                        if (!stack && !phone) TaskMode(state, chat, compact = narrow || midTurn || inline)
                        if (showMic) Dictate(voice, ready)
                        DeliveryActions(state, chat, text, hasContent, canSend, pending) { submit(it) }
                    }
                }) { children, bounds ->
                    val actions = children[1].measure(bounds.copy(minWidth = 0, minHeight = 0))
                    val width = (bounds.maxWidth - if (inline) actions.width else 0).coerceAtLeast(0)
                    val field = children[0].measure(bounds.copy(minWidth = width, maxWidth = width, minHeight = 0))
                    val total = if (inline) maxOf(actions.height, field.height) else actions.height + field.height
                    layout(bounds.maxWidth, total) {
                        field.placeRelative(0, if (inline) (total - field.height) / 2 else 0)
                        actions.placeRelative(if (inline) width else 0, total - actions.height)
                    }
                }
            }
        }
    }
}
