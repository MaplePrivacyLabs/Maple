package cloud.opensecret.maple.work

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

/** The query never leaves this composition. Search the local titles, without
 * loading the encrypted journals or contacting any of the computers. */
@Composable
internal fun PhoneLibrary(state: WorkState, home: WorkspaceListState, back: () -> Unit) {
    val live = state.phone != null && !state.busy && !state.resuming
    val query = home.query.trim()
    val results = remember(query, state.list.rows) {
        if (query.isEmpty()) state.list.rows else state.list.rows.filter { it.title.contains(query, ignoreCase = true) }
    }
    val selected = (home.selection as? Place.PhoneChat)?.id
    Column(Modifier.fillMaxSize().background(ink.sidebar)) {
        Header(s("All chats"), up = back) { NewChat(state) }
        Box(Modifier.padding(horizontal = 18.dp, vertical = 8.dp)) {
            SearchField(home.query, s("Search chat titles"), live, { text ->
                home.query = text
                home.libraryScroll.requestScrollToItem(0)
            }) {}
        }
        Status(state)
        if (results.isEmpty() && query.isNotEmpty()) {
            Caption(s("No matching chats"), Modifier.align(Alignment.CenterHorizontally).padding(20.dp))
        }
        LazyColumn(Modifier.fillMaxWidth().weight(1f).testTag("phone-library"), state = home.libraryScroll,
            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 6.dp)) {
            items(results, key = { it.id }) { row ->
                PhoneChatRow(state, row, selected == row.id, live, Modifier.animateItem())
            }
        }
    }
}

@Composable
internal fun PhoneChatRow(state: WorkState, chat: TaskSummary, selected: Boolean, live: Boolean, modifier: Modifier) {
    val work = LocalWork.current
    var menu by remember(chat.id) { mutableStateOf(false) }
    var deleting by remember(chat.id) { mutableStateOf(false) }
    val title = chat.title.ifBlank { s("New chat") }
    val canDelete = !chat.working && !chat.waiting
    Box(modifier) {
        WorkspaceRow(title, live, Modifier.testTag("open-phone-chat"), selected = selected, draft = chat.draft,
            kind = when {
                chat.waiting -> ActivityKind.PERMISSION
                chat.working -> ActivityKind.WORKING
                else -> null
            }, longPress = if (canDelete) ({ menu = true }) else null) {
            work.dispatch(state, Intent.OpenTask(chat.id))
        }
        if (canDelete) DropdownMenu(menu, { menu = false }) {
            DropdownMenuItem({ Text(s("Delete")) }, onClick = { menu = false; deleting = true },
                leadingIcon = { Icon(Icons.Outlined.DeleteOutline, null) }, modifier = Modifier.testTag("delete-phone-chat"))
        }
    }
    if (canDelete && deleting) {
        Confirm(s("Delete chat?"), s("Permanently delete “%@” from this phone?", title),
            s("Delete"), { deleting = false }, danger = true) {
            if (live && work.dispatch(state, Intent.DeletePhoneChat(chat.id, true))) deleting = false
        }
    }
}
