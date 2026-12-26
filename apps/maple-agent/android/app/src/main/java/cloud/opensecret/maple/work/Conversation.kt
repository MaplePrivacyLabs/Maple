package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.Send
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

@Composable
internal fun Conversation(frame: Screen, state: WorkState, chat: Chat, back: () -> Unit, bell: @Composable () -> Unit) {
    val work = LocalWork.current
    var draft by remember(chat.editor) { mutableStateOf(chat.draft) }
    Column(Modifier.fillMaxSize()) {
        Header(chat.title, back) { bell() }
        LazyColumn(Modifier.weight(1f).padding(horizontal = 18.dp), reverseLayout = true) {
            items(frame.rows.asReversed()) { row ->
                when (row.kind) {
                    RowKind.TOOL, RowKind.THINKING -> Caption(row.summary ?: s("Thinking"))
                    else -> Text(row.text, Modifier.padding(vertical = 10.dp))
                }
            }
        }
        Status(state)
        Row(Modifier.padding(12.dp), verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(
                draft, { draft = it; work.edit(chat.editor, it) },
                Modifier.weight(1f), enabled = !state.resuming && chat.canSend, maxLines = 5,
            )
            ToolButton(Icons.AutoMirrored.Outlined.Send, s("Send"), enabled = !state.busy && chat.canSend && draft.isNotBlank()) {
                work.dispatch(state, Intent.Submit(draft, chat.run?.let { Delivery.Queue(it) } ?: Delivery.Send))
            }
        }
    }
}
