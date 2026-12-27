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
    var removing by remember(chat.id) { mutableStateOf<PhoneDocument?>(null) }
    var menu by remember { mutableStateOf(false) }
    val ordered = remember(files) { files.asReversed().filter { it.generated } + files.filterNot { it.generated } }
    fun open(file: PhoneDocument) { work.dispatch(state, Intent.OpenPhoneFile(chat.id, file.id)) }
    fun remove(file: PhoneDocument) { work.dispatch(state, Intent.RemovePhoneFile(chat.id, file.id)) }
    val scroll = rememberLazyListState()
    if (files.isEmpty()) return
    var last by remember(chat.id) { mutableStateOf(files.last().id) }
    LaunchedEffect(files.last().id) {
        if (last != files.last().id) {
            last = files.last().id
            scroll.scrollToItem(if (files.last().generated) 0 else files.lastIndex)
        }
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        if (files.size > 2) Box {
            ToolButton(Icons.Outlined.FileCopy, s("Files"), Modifier.testTag("phone-file-menu")) { menu = true }
            DropdownMenu(menu, onDismissRequest = { menu = false }) {
                ordered.forEach { file ->
                    DropdownMenuItem(
                        text = { Text(file.name, maxLines = 3, overflow = TextOverflow.MiddleEllipsis) },
                        leadingIcon = { Icon(documentIcon(file.name), null,
                            tint = if (file.generated) ink.accent else ink.quiet) },
                        onClick = { menu = false; open(file) })
                }
            }
        }
        LazyRow(Modifier.weight(1f).padding(horizontal = 8.dp, vertical = 5.dp), state = scroll,
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            items(ordered, key = { it.id }) { file ->
                Surface(shape = RoundedCornerShape(13.dp),
                    color = if (file.generated) ink.accent.copy(alpha = .10f) else ink.sidebar) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Row(Modifier.testTag(if (file.generated) "phone-draft" else "phone-file")
                            .clickable(enabled = !state.busy) { open(file) }
                            .heightIn(min = 48.dp).padding(start = 11.dp, end = 7.dp),
                            verticalAlignment = Alignment.CenterVertically) {
                            Icon(documentIcon(file.name), null, Modifier.size(20.dp), tint = if (file.generated) ink.accent else ink.quiet)
                            Column(Modifier.widthIn(max = 185.dp).padding(start = 7.dp)) {
                                Text(file.name, style = label, maxLines = 1, overflow = TextOverflow.MiddleEllipsis,
                                    color = ink.heading)
                                Caption(if (file.generated) s("Draft") else LocalStrings.current.fileSize(file.size.toLong()))
                            }
                        }
                        if (chat.canSend) ToolButton(Icons.Outlined.Close, s("Remove %@", file.name),
                            Modifier.testTag("phone-remove"), enabled = !state.busy) {
                            if (chat.title.isEmpty()) remove(file) else removing = file
                        }
                    }
                }
            }
        }
    }
    if (chat.title.isEmpty()) Box(Modifier.padding(horizontal = 14.dp, vertical = 3.dp)) {
        Caption(s("Copies stay in this chat. Review results before sending them to the model."))
    }
    removing?.let { file ->
        AlertDialog(onDismissRequest = { removing = null },
            title = { Text(s("Remove from chat")) },
            text = { Text(s("This removes the copy and clears Python variables. Existing messages and other files stay in the chat.")) },
            confirmButton = { TextButton({ removing = null; remove(file) }) { Text(s("Remove from chat")) } },
            dismissButton = { TextButton({ removing = null }) { Text(s("Cancel")) } })
    }
}
