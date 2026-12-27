package cloud.opensecret.maple.work

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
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
import uniffi.maple_work_mobile.*

@Composable
internal fun NewChat(state: WorkState) {
    val work = LocalWork.current
    ToolButton(Icons.Outlined.EditNote, s("New chat"), Modifier.testTag("new-phone-chat"),
        enabled = !state.busy && !state.resuming) { work.dispatch(state, Intent.NewPhoneChat) }
}

@Composable
internal fun PhoneHeader(
    state: WorkState, chat: Chat, fresh: Boolean, back: () -> Unit, bell: @Composable () -> Unit,
    settings: () -> Unit,
) {
    val work = LocalWork.current
    var menu by remember { mutableStateOf(false) }
    val activity = state.activity.any { it.unread || it.needsReview }
    val named = chat.title.isNotEmpty()
    Box(Modifier.fillMaxWidth().heightIn(min = 58.dp).padding(horizontal = 6.dp),
        contentAlignment = Alignment.Center) {
        ToolButton(Icons.AutoMirrored.Outlined.ArrowBack, s("Back"), Modifier.align(Alignment.CenterStart),
            action = back)
        Box(Modifier.padding(horizontal = if (activity && !fresh) 96.dp else 48.dp)) {
            Column(Modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(14.dp)).testTag("phone-menu")
                .clickable(enabled = !state.resuming) { menu = true }.padding(horizontal = 6.dp),
                horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.Center) {
                if (named) Text(chat.title, color = ink.heading, style = label, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(s("This phone"), Modifier.weight(1f, fill = false), style = if (named) small else label,
                        color = if (named) ink.quiet else ink.heading, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Icon(Icons.Outlined.ExpandMore, null, Modifier.size(18.dp), tint = ink.quiet)
                }
            }
            DropdownMenu(menu, { menu = false }) {
                DropdownMenuItem({ Text(s("Files")) }, leadingIcon = { Icon(Icons.Outlined.Folder, null) },
                    trailingIcon = { state.phone?.documents?.size?.takeIf { it > 0 }?.let { Caption(it.toString()) } },
                    modifier = Modifier.testTag("phone-file-menu"),
                    enabled = !state.busy, onClick = { menu = false; work.dispatch(state, Intent.PhoneFiles(chat.id)) })
                HorizontalDivider(color = ink.border)
                DropdownMenuItem({ Text(s("Workspaces")) }, leadingIcon = { Icon(Icons.Outlined.ViewSidebar, null) },
                    enabled = !state.busy, onClick = { menu = false; work.dispatch(state, Intent.Workspaces) })
                DropdownMenuItem({ Text(s("Remote computers")) }, leadingIcon = { Icon(Icons.Outlined.Computer, null) },
                    enabled = !state.busy, onClick = { menu = false; work.dispatch(state, Intent.Computers) })
                DropdownMenuItem({ Text(s("Settings")) }, leadingIcon = { Icon(Icons.Outlined.Settings, null) },
                    onClick = { menu = false; settings() })
            }
        }
        Row(Modifier.align(Alignment.CenterEnd)) {
            if (activity) bell()
            if (!fresh) NewChat(state)
            else if (!activity) ToolButton(Icons.Outlined.Settings, s("Settings"),
                enabled = state.account?.services != null, action = settings)
        }
    }
}

@Composable
internal fun PhonePrivacy() {
    Column(Modifier.fillMaxWidth().padding(horizontal = 14.dp).semantics(mergeDescendants = true) {},
        horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            Icon(Icons.Outlined.Lock, null, Modifier.size(14.dp), tint = ink.quiet)
            Text(s("Chat history stays on this phone."), style = small, color = ink.quiet, textAlign = TextAlign.Center)
        }
        Text(s("Models run through Maple. Web lookups use Exa."), style = small, color = ink.quiet, textAlign = TextAlign.Center)
    }
}

@Composable
internal fun PhoneWelcome(state: WorkState, modifier: Modifier) {
    val work = LocalWork.current
    val paired = state.computers.any { it.pairing == PairState.PAIRED }
    Column(modifier, horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        PhonePrivacy()
        TextButton({
            work.dispatch(state, if (paired) Intent.Workspaces else Intent.Computers)
        }, Modifier.testTag(if (paired) "show-workspaces" else "remote-computers"), enabled = !state.busy && !state.resuming,
            colors = ButtonDefaults.textButtonColors(contentColor = ink.text)) {
            Icon(if (paired) Icons.Outlined.ViewSidebar else Icons.Outlined.Computer, null, Modifier.size(18.dp))
            Spacer(Modifier.width(8.dp))
            Text(s(if (paired) "Workspaces" else "Remote computers"), style = label)
        }
    }
}

@Composable
internal fun PhoneStatus(state: WorkState, chat: Chat? = null, compact: Boolean = false) {
    val work = LocalWork.current
    val active = state.list.rows.firstOrNull { it.working || it.waiting }
    if (chat != null && active != null && active.id != chat.id) {
        TextButton({ work.dispatch(state, Intent.OpenTask(active.id)) },
            Modifier.fillMaxWidth().testTag("active-phone-chat"), enabled = !state.busy && !state.resuming) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text(s("Return to active chat"), style = label)
                if (!compact) Caption(s("One chat can run at a time on this phone."))
            }
        }
        return
    }
    // Only an explicit Continue can restart inference. Retrying a save
    // or refreshing the model catalog must never replay a message.
    val notice = state.phone?.notice ?: return
    val (message, action) = when (notice) {
        PhoneNotice.INTERRUPTED -> "Reply interrupted" to Intent.ContinuePhone
        PhoneNotice.FAILED -> "Maple couldn’t finish the reply." to Intent.ContinuePhone
        PhoneNotice.UNSAVED -> "This chat couldn’t be saved." to Intent.RetryPhoneSave
        PhoneNotice.OFFLINE -> "Couldn’t load models." to Intent.Refresh
        PhoneNotice.FILES -> "Couldn’t add the selection. Check the format, names and sizes." to null
        PhoneNotice.LIMIT -> "This message is too long. Shorten it and try again." to null
    }
    val retry: @Composable () -> Unit = {
        if (action != null) {
            val resume = action == Intent.ContinuePhone
            OutlinedButton({ work.dispatch(state, action) },
                Modifier.testTag(if (resume) "continue-phone" else "retry-phone"),
                enabled = !state.busy && !state.resuming && (!resume || chat?.canSend == true)) {
                Text(s(if (resume) "Continue" else "Try again"))
            }
        }
    }
    val title = s(message)
    val modifier = Modifier.fillMaxWidth().padding(6.dp).testTag("phone-notice")
        .semantics { liveRegion = LiveRegionMode.Polite }
    if (LocalDensity.current.fontScale > 1.35f) {
        Column(modifier) { Text(title); retry() }
    } else {
        Row(modifier, verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Icon(if (notice == PhoneNotice.INTERRUPTED) Icons.Outlined.PauseCircle else Icons.Outlined.ErrorOutline,
                null, Modifier.size(18.dp), tint = ink.accent)
            Text(title, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
            retry()
        }
    }
}
