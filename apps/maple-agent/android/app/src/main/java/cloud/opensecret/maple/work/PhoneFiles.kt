package cloud.opensecret.maple.work

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.OpenMultipleDocuments
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

private val acceptedTypes = arrayOf(
    "application/pdf", "text/plain", "text/csv", "text/markdown", "application/json",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
)

@Composable
internal fun PhoneFilePicker(chat: Chat, ready: Boolean) {
    val imports = LocalWork.current.imports
    val draft = chat.draftScope
    val documents = rememberLauncherForActivityResult(OpenMultipleDocuments()) {
        imports.receive(it, photo = false, phone = true)
    }
    if (imports.preparing == draft) {
        Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) { SmallSpinner() }
    } else {
        ToolButton(Icons.Outlined.Add, s("Choose Files"), Modifier.testTag("phone-add-file"),
            enabled = ready && chat.canSend && imports.preparing == null) {
            imports.pick(draft, chat.id) { documents.launch(acceptedTypes) }
        }
    }
    if (imports.failed == draft) {
        AlertDialog(onDismissRequest = imports::dismiss, title = { Text(s("Couldn’t add the selection")) },
            text = { Text(s("Choose up to 12 distinct files, 6 MiB each and 12 MiB in total. PDFs can have up to 100 pages.")) },
            confirmButton = { TextButton(imports::dismiss) { Text(s("OK")) } })
    }
}

internal fun documentIcon(name: String) = when (name.substringAfterLast('.').lowercase()) {
    "csv", "xlsx" -> Icons.Outlined.TableChart
    "pdf" -> Icons.Outlined.PictureAsPdf
    else -> Icons.Outlined.Description
}

@Composable
internal fun PhoneFileTray(state: WorkState, chat: Chat, files: List<PhoneDocument>) {
    val work = LocalWork.current
    val scroll = rememberLazyListState()
    var last by remember(chat.id) { mutableStateOf(files.last().id) }
    LaunchedEffect(files.last().id) {
        if (last != files.last().id) {
            last = files.last().id
            scroll.scrollToItem(files.lastIndex)
        }
    }
    LazyRow(Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 5.dp), state = scroll,
        horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        items(files, key = { it.id }) { file ->
            Surface(shape = RoundedCornerShape(13.dp), color = ink.sidebar) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Row(Modifier.testTag("phone-file")
                        .clickable(enabled = !state.busy) { work.dispatch(state, Intent.OpenPhoneFile(chat.id, file.id)) }
                        .heightIn(min = 48.dp).padding(start = 11.dp, end = 6.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        Icon(documentIcon(file.name), null, Modifier.size(20.dp), tint = ink.quiet)
                        Column(Modifier.widthIn(max = 185.dp).padding(start = 7.dp)) {
                            Text(file.name, style = label, maxLines = 1, overflow = TextOverflow.MiddleEllipsis,
                                color = ink.heading)
                            Caption(LocalStrings.current.fileSize(file.size.toLong()))
                        }
                    }
                    ToolButton(Icons.Outlined.Close, s("Remove %@", file.name),
                        Modifier.testTag("phone-remove"), enabled = !state.busy && chat.canSend) {
                        work.dispatch(state, Intent.RemovePhoneFile(chat.id, file.id))
                    }
                }
            }
        }
    }
    Caption(s("Copies stay in this chat. Review results before sending them to the model."),
        Modifier.padding(horizontal = 14.dp, vertical = 3.dp))
}

@Composable
internal fun PhoneFileList(state: WorkState, chat: Chat) {
    val work = LocalWork.current
    val files = state.phone?.documents ?: return
    var removing by remember(chat.id) { mutableStateOf<PhoneDocument?>(null) }
    if (files.isEmpty()) {
        Column(Modifier.fillMaxSize().padding(32.dp), verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally) {
            Icon(Icons.Outlined.Folder, null, Modifier.size(48.dp), tint = ink.quiet)
            Text(s("No files yet"), Modifier.padding(vertical = 12.dp), style = MaterialTheme.typography.titleMedium)
            Caption(s("Tap + in the chat to add copies from your files."))
        }
        return
    }
    LazyColumn(Modifier.fillMaxSize().testTag("phone-files"), contentPadding = PaddingValues(bottom = 28.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (generated in listOf(true, false)) {
            val group = files.asReversed().filter { it.generated == generated }
            if (group.isEmpty()) continue
            item { Caption(s(if (generated) "Created by Maple" else "Added by you"), Modifier.padding(top = 12.dp)) }
            items(group, key = { it.id }) { file ->
                Surface(shape = RoundedCornerShape(14.dp), color = ink.sidebar) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Row(Modifier.weight(1f).testTag(if (file.generated) "phone-draft" else "phone-copy")
                            .semantics { contentDescription = file.name }
                            .clickable(enabled = !state.busy) { work.dispatch(state, Intent.OpenPhoneFile(chat.id, file.id)) }
                            .heightIn(min = 68.dp).padding(vertical = 11.dp, horizontal = 13.dp),
                            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(13.dp)) {
                            Icon(documentIcon(file.name), null, Modifier.size(24.dp), tint = if (generated) ink.accent else ink.quiet)
                            Column {
                                Text(file.name.substringBeforeLast('.').replace("_", "_\u200B"), style = label, color = ink.heading)
                                Row(horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                                    Caption(file.name.substringAfterLast('.').uppercase() + " · " + LocalStrings.current.fileSize(file.size.toLong()))
                                    if (file.pending) Caption(s("Selected"))
                                }
                            }
                        }
                        if (chat.canSend) Box {
                            var actions by remember { mutableStateOf(false) }
                            ToolButton(Icons.Outlined.MoreHoriz, s("More"), Modifier.testTag("phone-file-actions"),
                                enabled = !state.busy) { actions = true }
                            DropdownMenu(actions, onDismissRequest = { actions = false }) {
                                DropdownMenuItem(text = { Text(s("Remove from chat")) },
                                    leadingIcon = { Icon(Icons.Outlined.DeleteOutline, null) },
                                    onClick = { actions = false; removing = file })
                            }
                        }
                    }
                }
            }
        }
    }
    removing?.let { file ->
        AlertDialog(onDismissRequest = { removing = null },
            title = { Text(s("Remove from chat")) },
            text = { Text(s("This removes the copy and clears Python variables. Existing messages and other files stay in the chat.")) },
            confirmButton = { TextButton({
                removing = null
                work.dispatch(state, Intent.RemovePhoneFile(chat.id, file.id))
            }) { Text(s("Remove from chat")) } },
            dismissButton = { TextButton({ removing = null }) { Text(s("Cancel")) } })
    }
}
