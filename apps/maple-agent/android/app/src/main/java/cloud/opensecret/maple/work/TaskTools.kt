package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

@Composable
internal fun CommandList(state: WorkState, choices: List<CommandChoice>) {
    val work = LocalWork.current
    var query by remember { mutableStateOf("") }
    val matches = remember(query, choices) {
        val term = query.trim()
        choices.filter { ("/" + it.name).contains(term, true) || it.description.contains(term, true) }
    }
    SearchField(query, s("Search skills and templates"), !state.busy, { query = it }) {}
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(9.dp), contentPadding = PaddingValues(bottom = 36.dp)) {
        item {
            SectionLabel(s("Conversation"))
            RowAction(s("Ask a side question"), Icons.Outlined.Forum, enabled = !state.busy) { work.dispatch(state, Intent.Ask("")) }
        }
        item {
            RowAction(s("Compact context"), Icons.Outlined.Compress,
                enabled = !state.busy && state.chat?.run == null && state.chat?.canSend == true) { work.dispatch(state, Intent.Compact) }
        }
        item {
            SectionLabel(s("Skills and templates"))
            Caption(s("Choose a command to insert it before your draft. The computer expands it when you submit."))
        }
        if (matches.isEmpty()) item { Caption(s(if (choices.isEmpty()) "No commands available" else "No matching commands")) }
        items(matches) { command ->
            RowAction("/" + command.name, caption = listOfNotNull(command.hint, command.description)
                .filter(String::isNotBlank).joinToString("\n"), enabled = !state.busy) {
                work.dispatch(state, Intent.InsertCommand(command.name))
            }
        }
        item {
            RowAction(s("Review project trust"), Icons.Outlined.FolderSpecial, enabled = !state.busy) {
                work.dispatch(state, Intent.ProjectTrust)
            }
        }
    }
}

@Composable
internal fun SideQuestion(state: WorkState, turns: List<Aside>) {
    val work = LocalWork.current
    val focus = LocalFocusManager.current
    var text by remember { mutableStateOf("") }
    val list = rememberLazyListState()
    val streaming = turns.lastOrNull()?.status == AnswerState.STREAMING
    val follow by remember { derivedStateOf { !list.canScrollForward } }
    LaunchedEffect(turns.size) { if (turns.isNotEmpty()) list.scrollToItem(turns.lastIndex) }
    LaunchedEffect(turns.lastOrNull()?.answer?.length) {
        if (follow && turns.isNotEmpty()) list.scrollToItem(turns.lastIndex, Int.MAX_VALUE / 2)
    }
    Column(Modifier.fillMaxSize().padding(bottom = 9.dp), verticalArrangement = Arrangement.spacedBy(9.dp)) {
        Caption(s("Uses this task’s context and model without adding messages to the task. Leaving the task closes the side conversation."))
        if (turns.isNotEmpty()) Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
            TextButton({ work.dispatch(state, Intent.ClearAside) }, enabled = !state.busy) { Text(s("Clear")) }
        }
        LazyColumn(Modifier.fillMaxWidth().weight(1f), state = list, verticalArrangement = Arrangement.spacedBy(18.dp)) {
            items(turns) { turn ->
                Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                    Surface(Modifier.align(Alignment.End).padding(start = 30.dp), shape = RoundedCornerShape(17.dp),
                        color = ink.bubble, contentColor = ink.text) {
                        Text(turn.question, Modifier.padding(horizontal = 15.dp, vertical = 11.dp))
                    }
                    if (turn.answer.isNotEmpty()) SelectionContainer { Text(turn.answer) }
                    when (turn.status) {
                        AnswerState.STREAMING -> SmallSpinner()
                        AnswerState.FAILED -> Caption(s("Couldn’t finish this answer."))
                        AnswerState.INTERRUPTED -> Caption(s("Connection interrupted. This answer may be incomplete."))
                        AnswerState.FINISHED -> Unit
                    }
                }
            }
        }
        OutlinedTextField(text, { text = it }, Modifier.fillMaxWidth().testTag("aside-input"), maxLines = 5,
            shape = RoundedCornerShape(19.dp), placeholder = { Text(s("Side question")) },
            trailingIcon = {
                ToolButton(Icons.Outlined.ArrowUpward, s("Ask"), Modifier.testTag("ask-side"),
                    enabled = text.isNotBlank() && !streaming && !state.busy, tinted = true) {
                    if (work.dispatch(state, Intent.Ask(text))) { text = ""; focus.clearFocus() }
                }
            })
    }
}

@Composable
internal fun FolderBrowser(state: WorkState, page: DirectoryPage) {
    val work = LocalWork.current
    fun send(action: FolderAction) { work.dispatch(state, Intent.Folder(action)) }
    var create by remember(page.path) { mutableStateOf(false) }
    if (create) {
        var name by remember { mutableStateOf("") }
        fun submit() {
            if (name.isNotBlank() && !state.busy) { create = false; send(FolderAction.Create(name)) }
        }
        AlertDialog(onDismissRequest = { create = false }, title = { Text(s("Create folder")) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Caption(page.path)
                    WorkField(name, { name = it }, s("Folder name"), submit = ::submit)
                }
            },
            dismissButton = { TextButton({ create = false }) { Text(s("Cancel")) } },
            confirmButton = { TextButton(::submit, enabled = name.isNotBlank() && !state.busy) { Text(s("Create")) } })
    }
    key(page.path) {
        LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(9.dp), contentPadding = PaddingValues(bottom = 32.dp)) {
            item {
                InfoBlock {
                    state.selected?.let { Text(it.displayName(), style = label) }
                    SelectionContainer { Text(page.path, style = small, fontFamily = Mono) }
                }
            }
            item { Primary(s("Use this folder"), enabled = !state.busy) { send(FolderAction.Review) } }
            if (page.hasParent) item {
                RowAction(s("Parent folder"), Icons.Outlined.DriveFolderUpload, enabled = !state.busy) { send(FolderAction.Parent) }
            }
            item { RowAction(s("Create folder"), Icons.Outlined.CreateNewFolder, enabled = !state.busy) { create = true } }
            item { ToggleRow(s("Show hidden folders"), page.hidden, enabled = !state.busy) { send(FolderAction.Hidden(it)) } }
            item { SectionLabel(s("Folders")) }
            if (page.contents.isEmpty()) item { Caption(s("No folders here")) }
            items(page.contents, key = { it.path }) { folder ->
                RowAction(folder.name, Icons.Outlined.Folder, enabled = !state.busy) { send(FolderAction.Enter(folder.path)) }
            }
            if (page.more) item {
                RowAction(s("More folders"), Icons.Outlined.ExpandMore, enabled = !state.busy) { send(FolderAction.More) }
            }
        }
    }
}

@Composable
internal fun ProjectTrust(state: WorkState, info: TrustInfo) {
    val work = LocalWork.current
    var confirm by remember(info.path) { mutableStateOf(false) }
    SectionLabel(s("Project on computer"))
    InfoBlock {
        state.selected?.let { Text(it.displayName(), style = label) }
        SelectionContainer { Text(info.path, style = small, fontFamily = Mono) }
        Text(s(when (info.trusted) { true -> "Trusted"; false -> "Restricted"; null -> "No decision yet" }), color = ink.accent)
    }
    SectionLabel(s("Resources available with trust"))
    if (info.features.isEmpty()) Caption(s("No protected project resources reported."))
    for (feature in info.features) {
        Text(when (feature) {
            "skills" -> s("Project skills")
            "prompt_templates" -> s("Prompt templates")
            "system_prompt" -> s("Project system prompt")
            else -> feature
        })
    }
    Caption(s("Project instructions can influence the agent. Only trust folders from sources you know. Trust applies to this project on the computer. Task permissions are separate."))
    if (info.available) {
        if (info.trusted != true) RowAction(s("Trust project"), Icons.Outlined.Verified, enabled = !state.busy) { confirm = true }
        if (info.trusted != false) RowAction(s("Keep restricted"), Icons.Outlined.Lock, enabled = !state.busy) {
            work.dispatch(state, Intent.SetTrust(info.path, false))
        }
    } else Caption(s("Project trust is unavailable on this computer."))
    if (info.selecting) Primary(s("Choose model for new task"), enabled = !state.busy) {
        work.dispatch(state, Intent.Folder(FolderAction.Choose))
    } else RowAction(s("View commands"), Icons.Outlined.Terminal, enabled = !state.busy) { work.dispatch(state, Intent.Commands) }
    if (confirm) Confirm(s("Trust project instructions?"), info.path, s("Trust"), { confirm = false }) {
        confirm = false
        work.dispatch(state, Intent.SetTrust(info.path, true))
    }
}
