package cloud.opensecret.maple.work

import android.content.ClipboardManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

@Composable
internal fun AttachmentMenu(state: WorkState, chat: Chat, enabled: Boolean, phone: Boolean = false) {
    val work = LocalWork.current
    val imports = work.imports
    val context = LocalContext.current
    val draft = chat.draftScope
    val localChat = if (phone) chat.id else null
    val documents = rememberLauncherForActivityResult(OpenMultipleDocuments()) { imports.receive(it, false, phone) }
    val photos = rememberLauncherForActivityResult(PickMultipleVisualMedia(10)) { imports.receive(it, true, phone) }
    var show by remember { mutableStateOf(false) }
    val available = imports.preparing == null && if (phone) (state.phone?.documents?.size ?: 12) < 12
        else chat.attachments.size < 10
    Box {
        if (imports.preparing == draft) {
            Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) { SmallSpinner() }
        } else ToolButton(Icons.Outlined.Add, s("Attachments and commands"),
            Modifier.testTag(if (phone) "phone-add-file" else "add-file"), enabled) { show = true }
        DropdownMenu(show, onDismissRequest = { show = false }) {
            Choice(s("Photo Library"), Icons.Outlined.PhotoLibrary, available) {
                show = false
                imports.pick(draft, localChat) { photos.launch(PickVisualMediaRequest(PickVisualMedia.ImageOnly)) }
            }
            Choice(s("Choose Files"), Icons.Outlined.FolderOpen, available) {
                show = false
                imports.pick(draft, localChat) { documents.launch(if (phone) acceptedTypes else arrayOf("*/*")) }
            }
            Choice(s("Paste image"), Icons.Outlined.ContentPaste, available) {
                show = false
                imports.pick(draft, localChat) {
                    // Do not inspect the clipboard until this explicit tap.
                    val clip = checkNotNull(context.getSystemService(ClipboardManager::class.java)?.primaryClip)
                    require(clip.itemCount in 1..10)
                    imports.receive(List(clip.itemCount) { checkNotNull(clip.getItemAt(it).uri) }, true, phone)
                }
            }
            if (phone) return@DropdownMenu
            HorizontalDivider()
            Choice(s("Ask a side question"), Icons.Outlined.Forum) {
                show = false
                work.dispatch(state, Intent.Ask(""))
            }
            Choice(s("Skills and commands"), Icons.Outlined.Terminal) {
                show = false
                work.dispatch(state, Intent.Commands)
            }
        }
    }
    if (imports.failed == draft) {
        AlertDialog(onDismissRequest = imports::dismiss, title = { Text(s("Couldn’t add the selection")) },
            text = { Text(if (phone) s("Choose up to 12 distinct files, 6 MiB each and 12 MiB in total. PDFs can have up to 100 pages.")
                else s("Choose up to 10 files. Each image can be up to 10 MiB and other files up to 30 MiB. Try again when the task is ready.")) },
            confirmButton = { TextButton(imports::dismiss) { Text(s("OK")) } })
    }
}

@Composable
internal fun AttachmentTray(chat: Chat, state: WorkState) {
    val work = LocalWork.current
    LazyRow(Modifier.fillMaxWidth().testTag("attachments").padding(horizontal = 8.dp, vertical = 5.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        items(chat.attachments, key = { it.operation }) { file ->
            Surface(shape = RoundedCornerShape(13.dp), color = ink.sidebar) {
                Row(Modifier.padding(start = 11.dp), verticalAlignment = Alignment.CenterVertically) {
                    when (file.phase) {
                        UploadPhase.UPLOADING -> CircularProgressIndicator(
                            progress = { file.sent.toFloat() / maxOf(1uL, file.total).toFloat() },
                            modifier = Modifier.size(20.dp), strokeWidth = 2.dp)
                        UploadPhase.READY -> Icon(Icons.Outlined.CheckCircle, null, Modifier.size(20.dp), tint = ink.green)
                        UploadPhase.FAILED -> Icon(Icons.Outlined.WarningAmber, null, Modifier.size(20.dp), tint = ink.accent)
                    }
                    Column(Modifier.widthIn(max = 185.dp).padding(start = 7.dp, top = 7.dp, bottom = 7.dp)) {
                        Text(file.name, style = label, maxLines = 1, overflow = TextOverflow.Ellipsis, color = ink.heading)
                        Caption(when (file.phase) {
                            UploadPhase.UPLOADING -> s("Uploading…")
                            UploadPhase.FAILED -> s("Upload failed. Remove and retry.")
                            UploadPhase.READY -> s("Ready · %@", LocalStrings.current.fileSize(file.total.toLong()))
                        })
                    }
                    ToolButton(Icons.Outlined.Close, s("Remove %@", file.name), Modifier.testTag("discard-file"),
                        enabled = !state.busy) { work.dispatch(state, Intent.DiscardFile(file.operation)) }
                }
            }
        }
    }
}
