package cloud.opensecret.maple.work

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import uniffi.maple_work_mobile.*

private val Panel.title: String get() = when (this) {
    is Panel.Models -> if (project != null) "New task" else "Change model"
    is Panel.Features -> "Tools and integrations"
    is Panel.Maintenance -> "Computer updates"
    is Panel.Agents -> "Subagents"
    is Panel.FullOutput -> "Full output"
    is Panel.PreviewTool -> if (report?.thinking == true) "Thinking" else "Action details"
    is Panel.Side -> "Side question"
    is Panel.Commands -> "Commands"
    is Panel.Folders -> "Browse folders"
    is Panel.Trust -> "Project trust"
    is Panel.PhoneFiles -> "Files"
    is Panel.Preview -> "Preview"
    is Panel.Details -> "Task details"
}

@Composable
internal fun WorkPanel(state: WorkState, panel: Panel, hasMessages: Boolean, preview: ULong) {
    val work = LocalWork.current
    // A reference to a local function can compare equal across panels
    // even when its captured ticket changed. Bind the displayed frame.
    val files = state.chat?.takeIf { panel is Panel.Preview && state.phone != null }
    PanelPage(s(panel.title), state.busy, close = { work.dispatch(state, Intent.DismissPanel) },
        files = files?.let { chat -> { work.dispatch(state, Intent.PhoneFiles(chat.id)); Unit } }) {
        Status(state)
        when (panel) {
            is Panel.Models -> ModelList(state, panel, hasMessages)
            is Panel.Side -> SideQuestion(state, panel.turns)
            is Panel.Commands -> CommandList(state, panel.choices)
            is Panel.Folders -> FolderBrowser(state, panel.page)
            is Panel.PhoneFiles -> state.chat?.let { PhoneFileList(state, it) }
            is Panel.Preview -> FilePreview(preview, state.phone != null)
            is Panel.FullOutput -> FullOutput(preview)
            is Panel.PreviewTool -> ToolDetails(panel.report)
            else -> key(panel.title) {
                Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(bottom = 36.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    when (panel) {
                        is Panel.Features -> ComputerFeaturesView(state, panel.info)
                        is Panel.Maintenance -> ComputerUpdates(state, panel.snapshot.details())
                        is Panel.Agents -> {
                            AgentRows(state)
                            RowAction(s("Refresh"), Icons.Outlined.Refresh, enabled = !state.busy) {
                                work.dispatch(state, Intent.Refresh)
                            }
                        }
                        is Panel.Trust -> ProjectTrust(state, panel.info)
                        is Panel.Details -> TaskDetails(state, panel.info)
                        else -> Unit
                    }
                }
            }
        }
    }
}

// Full-height pages leave room for the keyboard and long lists. Don't let
// the platform hide a sheet while Rust is settling an admitted command.
@Composable
internal fun PanelPage(
    title: String, busy: Boolean, close: () -> Unit, editing: Boolean = false, files: (() -> Unit)? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val dismiss: () -> Unit = { if (!busy && !editing) close() }
    Dialog(onDismissRequest = dismiss, properties = DialogProperties(
        dismissOnClickOutside = false, usePlatformDefaultWidth = false, decorFitsSystemWindows = false)) {
        BackHandler(onBack = dismiss)
        Surface(Modifier.fillMaxSize(), color = ink.paper, contentColor = ink.text) {
            Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding(), horizontalAlignment = Alignment.CenterHorizontally) {
                Header(title) {
                    if (files != null) ToolButton(Icons.Outlined.Folder, s("Files"),
                        Modifier.testTag("phone-back-to-files"), enabled = !busy, action = files)
                    if (busy) SmallSpinner()
                    if (!editing) TextButton(dismiss, enabled = !busy, modifier = Modifier.testTag("panel-done")) { Text(s("Done")) }
                }
                Column(Modifier.widthIn(max = 720.dp).fillMaxSize().padding(horizontal = 18.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp), content = content)
            }
        }
    }
}

@Composable
private fun ModelList(state: WorkState, panel: Panel.Models, hasMessages: Boolean) {
    val work = LocalWork.current
    val names = LocalModelNames.current
    var query by remember { mutableStateOf("") }
    SearchField(query, s("Search models"), !state.busy, { query = it }) {}
    Caption(s(if (panel.project == null && (hasMessages || state.chat?.earlier == true))
        "Your selection applies to the next message you send."
        else "Your choice becomes the default for new tasks on this computer."))
    val rows = remember(panel, query, names) {
        panel.choices.distinct().sortedByDescending { it == panel.saved }.filter {
            it.contains(query.trim(), true) || names[it]?.contains(query.trim(), true) == true
        }
    }
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp), contentPadding = PaddingValues(bottom = 32.dp)) {
        items(rows, key = { it }) { id ->
            RowAction(modelName(id), caption = id.takeIf { names[id] != null && names[id] != id },
                enabled = !state.busy, end = {
                    if (id == panel.saved) {
                        Text(s("Default"), color = ink.accent, style = small)
                        Icon(Icons.Outlined.CheckCircle, s("Selected"), tint = ink.accent)
                    } else if (id == (state.chat?.nextModel ?: state.chat?.model)) {
                        Icon(Icons.Outlined.Check, s("Selected"), tint = ink.accent)
                    }
                }) { work.dispatch(state, Intent.PickModel(id)) }
        }
    }
}

@Composable
private fun effort(value: String): String = when (value) {
    "off" -> s("Off")
    "minimal" -> s("Minimal")
    "low" -> s("Low")
    "medium" -> s("Medium")
    "high" -> s("High")
    "xhigh" -> s("Extra high")
    "max" -> s("Maximum")
    else -> value
}

@Composable
private fun TaskDetails(state: WorkState, info: Inspection) {
    val work = LocalWork.current
    fun send(action: Intent) { work.dispatch(state, action) }
    SectionLabel(s("Model"))
    InfoBlock {
        info.model?.let { id ->
            Text(modelName(id), style = label)
            if (id != modelName(id)) Caption(id)
        }
        state.chat?.nextModel?.let { Detail(s("Next turn"), modelName(it)) }
        if (state.chat?.canChooseModel == true) TextButton({ send(Intent.ChooseModel(null)) }, enabled = !state.busy) {
            Text(s("Change model"))
        }
    }
    info.effort?.let { level ->
        if (info.levels.isNotEmpty()) ValueMenu(s("Thinking effort"), Icons.Outlined.Psychology, level,
            info.levels.map { it to effort(it) }, !state.busy) { send(Intent.SetEffort(it)) }
    }
    SectionLabel(s("Context"))
    val used = info.used
    val capacity = info.capacity
    if (used != null && capacity != null && capacity > 0) {
        Caption(s("%lld of %lld tokens", used, capacity))
        LinearProgressIndicator(progress = { (used.toFloat() / capacity).coerceIn(0f, 1f) },
            modifier = Modifier.fillMaxWidth(), color = ink.accent, trackColor = ink.border)
    } else Caption(s("Unavailable"))
    SectionLabel(s("Subagents"))
    AgentRows(state)
    SectionLabel(s("Task integrations"))
    val integrations = info.integrations
    when {
        integrations == null -> Caption(s("Unavailable"))
        integrations.isEmpty() -> Caption(s("No integrations configured"))
        else -> integrations.sortedBy { !it.agent }.forEach { item ->
            val computerUse = !item.agent && item.name == "cua-driver"
            val name = when {
                computerUse -> s("Computer use")
                item.agent && item.name == "maple" -> s("Maple subagents")
                else -> item.displayName
            }
            val hint = when {
                !item.available -> s("Set up on the computer")
                computerUse -> s("Let Maple see the screen and use apps on this computer.")
                else -> item.description
            }
            ToggleRow(name, item.enabled, hint, !state.busy && (item.enabled || item.available)) {
                send(Intent.ToggleIntegration(item.name, item.agent, it))
            }
        }
    }
    Caption(s("Changes apply to this task. Set up providers, sign-ins and computer permissions on the computer."))
    SectionLabel(s("Project"))
    RowAction(s("Review project trust"), Icons.Outlined.FolderSpecial, enabled = !state.busy) { send(Intent.ProjectTrust) }
    RowAction(s("Skills and commands"), Icons.Outlined.Terminal, enabled = !state.busy) { send(Intent.Commands) }
    RowAction(s("Refresh details"), Icons.Outlined.Refresh, enabled = !state.busy) { send(Intent.Inspect) }
}

@Composable
private fun AgentRows(state: WorkState) {
    val work = LocalWork.current
    var stopping by remember { mutableStateOf<String?>(null) }
    val children = state.chat?.agents ?: run { Caption(s("Unavailable")); return }
    if (children.isEmpty()) Caption(s("No subagents running"))
    for (child in children) key(child.id) {
        InfoBlock {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
                SmallSpinner()
                Text(child.provider.orEmpty().replaceFirstChar { it.uppercase() }, Modifier.weight(1f), style = label)
                if (child.background) Caption(s("Background"))
                if (child.canStop) TextButton({ stopping = child.id }, enabled = !state.busy) {
                    Text(s("Stop"), color = MaterialTheme.colorScheme.error)
                }
            }
            child.model?.let { Caption(modelName(it)) }
            SelectionContainer { Text(child.task) }
            Caption(child.activity ?: s("Working"), lines = 2)
            Caption(s("%llus at last check", child.elapsedMs / 1000u))
        }
    }
    children.find { it.id == stopping && it.canStop }?.let { child ->
        Confirm(s("Stop this subagent?"), child.task, s("Stop subagent"), { stopping = null }, true) {
            stopping = null
            work.dispatch(state, Intent.StopChild(child.id))
        }
    }
}
