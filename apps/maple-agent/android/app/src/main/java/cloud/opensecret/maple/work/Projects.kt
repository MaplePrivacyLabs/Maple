package cloud.opensecret.maple.work

import android.icu.text.DisplayContext
import android.icu.text.RelativeDateTimeFormatter
import android.icu.text.RelativeDateTimeFormatter.RelativeUnit
import android.icu.util.ULocale
import android.text.format.DateUtils
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.Sort
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.util.Locale
import kotlinx.coroutines.delay
import uniffi.maple_work_mobile.*

private sealed interface OrganizationForm {
    class Rename(val task: TaskSummary? = null, val project: Project? = null) : OrganizationForm
    class Remove(val task: TaskSummary) : OrganizationForm
    class Archive(val project: Project) : OrganizationForm
    class Reopen(val task: TaskSummary) : OrganizationForm
    class Order(val rows: List<Pair<String, String>>, val pinned: Boolean? = null) : OrganizationForm
}

@Composable
internal fun Projects(state: WorkState, back: () -> Unit, bell: @Composable () -> Unit, forget: (Peer) -> Unit) {
    val work = LocalWork.current
    val peer = state.selected ?: return
    val list = state.list
    val normal = list.scope == Shelf.Projects
    val available = !state.busy && !state.resuming
    var form by remember { mutableStateOf<OrganizationForm?>(null) }
    var searching by remember { mutableStateOf(list.scope is Shelf.Search) }
    var query by remember { mutableStateOf((list.scope as? Shelf.Search)?.text.orEmpty()) }
    var choosing by remember { mutableStateOf(false) }
    var add by remember { mutableStateOf(false) }
    var filter by remember { mutableStateOf(false) }
    var opening by remember { mutableStateOf<String?>(null) }
    val locale = workLocale
    val ages = remember(locale) { TaskAge(locale) }
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(Unit) {
        while (true) { delay(60_000); now = System.currentTimeMillis() }
    }
    LaunchedEffect(state.ticket, state.busy) { if (!state.busy) opening = null }
    val start = state.projects.filter { it.canCreate }
    fun send(intent: Intent) = work.dispatch(state, intent)
    fun arrange(action: Organize) = send(Intent.Organize(action))
    fun newTask(project: Project) {
        if (send(Intent.StartTask(project.root))) opening = ""
    }
    fun show(shelf: Shelf) {
        if (arrange(Organize.Show(shelf))) {
            searching = shelf is Shelf.Search
            if (!searching) query = ""
            filter = false
        }
    }
    fun closeSearch() {
        if (list.scope is Shelf.Search) show(Shelf.Projects)
        else { searching = false; query = "" }
    }
    BackHandler(searching) { closeSearch() }
    val unread = remember(state.activity, peer.endpoint) {
        state.activity.filter { it.unread && it.endpoint == peer.endpoint }.associateBy { it.task }
    }

    fun LazyListScope.rows(tasks: List<TaskSummary>) {
        items(tasks, key = { "task:${it.id}" }, contentType = { "task" }) { task ->
            val age = remember(task.updatedMs, now, ages) { ages.format(task.updatedMs, now) }
            TaskLine(task, age, unread[task.id]?.kind, !normal, task.id == opening,
                state.list.personal, available, state.unresolved, Modifier.animateItem(),
                edit = { form = it }, change = { arrange(Organize.Task(task.id, it)) },
                open = { if (send(Intent.OpenTask(task.id))) opening = task.id })
        }
    }

    Column(Modifier.fillMaxSize().background(ink.sidebar)) {
        Header(up = back) {
            ToolButton(if (searching) Icons.Outlined.Close else Icons.Outlined.Search,
                if (searching) s("Clear search") else s("Search tasks and projects"), enabled = available) {
                if (searching) closeSearch() else searching = true
            }
            bell()
            MoreMenu(s("Computer options"), available) { close ->
                Choice(s("Refresh"), Icons.Outlined.Refresh) { close(); send(Intent.Refresh) }
                Choice(s("Tools and integrations"), Icons.Outlined.Tune) {
                    close(); send(Intent.Features(FeatureAction.Read))
                }
                Choice(s("Computer updates"), Icons.Outlined.SystemUpdateAlt) {
                    close(); send(Intent.Maintenance(UpdateAction.Status))
                }
                Choice(s("Forget computer"), Icons.Outlined.LinkOff) { close(); forget(peer) }
            }
        }
        key(list.scope) {
            LazyColumn(
                Modifier.fillMaxWidth().weight(1f).testTag("task-browser"),
                contentPadding = PaddingValues(17.dp, 6.dp, 17.dp, 42.dp),
            ) {
                item("computer") {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
                        Icon(Icons.Outlined.Computer, null, Modifier.size(22.dp), tint = ink.quiet)
                        Text(peer.displayName(), Modifier.weight(1f), style = label, fontSize = 17.sp, maxLines = 2)
                        Caption(peer.suffix)
                        Dot(if (state.resuming) ink.quiet else ink.green)
                    }
                    Spacer(Modifier.height(18.dp))
                    Status(state)
                    AnimatedVisibility(searching) {
                        SearchField(query, s("Search tasks and projects"), available, { query = it }) {
                            if (it.isBlank()) closeSearch() else show(Shelf.Search(it))
                        }
                    }
                    if (normal && !searching && start.isNotEmpty()) {
                        Row(Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(ink.surface)
                            .clickable(enabled = available) {
                                if (start.size > 1) choosing = true else newTask(start.single())
                            }.testTag("new-task").padding(15.dp), verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            Icon(Icons.Outlined.EditNote, null, tint = ink.accent)
                            Text(s("New task"), Modifier.weight(1f), style = label, fontSize = 17.sp)
                            if (opening == "") SmallSpinner()
                            else if (start.size > 1) Icon(Icons.Outlined.ExpandMore, null, tint = ink.quiet)
                        }
                    }
                    Spacer(Modifier.height(8.dp))
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Box(Modifier.weight(1f)) {
                            TextButton({ filter = true }, enabled = available) {
                                Text(s(when (list.scope) {
                                    Shelf.Projects -> "Projects"
                                    Shelf.Active -> "Active tasks"
                                    Shelf.Settled -> "Settled"
                                    Shelf.Archived -> "Archived"
                                    Shelf.Pinned -> "Pinned"
                                    is Shelf.Search -> "Results"
                                }), style = label, color = ink.quiet)
                                Icon(Icons.Outlined.KeyboardArrowDown, null, tint = ink.quiet)
                            }
                            DropdownMenu(filter, { filter = false }) {
                                Choice(s("Projects"), Icons.Outlined.Folder) { show(Shelf.Projects) }
                                Choice(s("Pinned (%llu)", list.pinCount), Icons.Outlined.PushPin) { show(Shelf.Pinned) }
                                Choice(s("Active tasks"), Icons.Outlined.Circle) { show(Shelf.Active) }
                                Choice(s("Settled"), Icons.Outlined.CheckCircle) { show(Shelf.Settled) }
                                Choice(s("Archived (%llu)", list.archived), Icons.Outlined.Archive) { show(Shelf.Archived) }
                            }
                        }
                        if (list.personal) {
                            Box {
                                var sorting by remember { mutableStateOf(false) }
                                ToolButton(Icons.AutoMirrored.Outlined.Sort, s("Manual order"), enabled = available) { sorting = true }
                                DropdownMenu(sorting, { sorting = false }) {
                                    Choice(s("Last updated"), Icons.Outlined.Schedule, checked = !list.manual) {
                                        sorting = false; arrange(Organize.Manual(false))
                                    }
                                    Choice(s("Manual order"), Icons.Outlined.FormatListNumbered, checked = list.manual) {
                                        sorting = false; arrange(Organize.Manual(true))
                                    }
                                    if (state.projects.size > 1) Choice(s("Reorder projects"), Icons.Outlined.Folder) {
                                        sorting = false
                                        form = OrganizationForm.Order(state.projects.map { it.root to it.name })
                                    }
                                    OrderChoices(list.rows) { sorting = false; form = it }
                                }
                            }
                        }
                        Box {
                            ToolButton(Icons.Outlined.CreateNewFolder, s("Add project"), enabled = available) { add = true }
                            DropdownMenu(add, { add = false }) {
                                Choice(s("Browse folders"), Icons.Outlined.FolderOpen) {
                                    add = false; send(Intent.Folder(FolderAction.Home))
                                }
                                Choice(s("New project"), Icons.Outlined.Add) {
                                    add = false; send(Intent.Folder(FolderAction.NewProject))
                                }
                            }
                        }
                    }
                }
                if (normal) {
                    if (state.projects.isEmpty() && available) item {
                        SectionTitle(s("No projects"))
                        Caption(s("Open a project on this computer to get started."))
                        TextButton({ send(Intent.Folder(FolderAction.Home)) }) { Text(s("Browse folders")) }
                    }
                    for (project in state.projects) {
                        item("project:${project.root}") {
                            if (project != state.projects.first()) HorizontalDivider(Modifier.padding(vertical = 8.dp), color = ink.border)
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Row(
                                    Modifier.weight(1f).heightIn(min = 48.dp).clip(RoundedCornerShape(10.dp))
                                        .clickable(enabled = list.personal && project.editable && available) {
                                            arrange(Organize.Project(project.root, ProjectEdit.Fold(!project.collapsed)))
                                        }.padding(horizontal = 6.dp),
                                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp),
                                ) {
                                    Icon(if (project.collapsed) Icons.Outlined.Folder else Icons.Outlined.FolderOpen,
                                        null, modifier = Modifier.size(20.dp), tint = ink.quiet)
                                    Text(project.name, style = label, color = ink.heading, fontSize = 16.sp, maxLines = 2)
                                }
                                if (project.canCreate) ToolButton(Icons.Outlined.EditNote, s("New task"), enabled = available) {
                                    newTask(project)
                                }
                                if (project.canCreate || (list.personal && project.editable)) {
                                    MoreMenu(s("Project options"), available) { close ->
                                        if (project.canCreate) Choice(s("Choose starting model"), Icons.Outlined.Memory) {
                                            close(); send(Intent.ChooseModel(project.root))
                                        }
                                        if (list.personal && project.editable) {
                                            Choice(s("Rename project"), Icons.Outlined.Edit) {
                                                close(); form = OrganizationForm.Rename(project = project)
                                            }
                                            OrderChoices(project.tasks) { close(); form = it }
                                            Choice(s("Archive project"), Icons.Outlined.Archive, enabled = !state.unresolved) {
                                                close(); form = OrganizationForm.Archive(project)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if (!project.collapsed) {
                            if (project.tasks.isEmpty()) item { Caption(s("No tasks yet"), Modifier.padding(18.dp)) }
                            rows(project.tasks)
                            if (project.moreActive) item {
                                TextButton({ send(Intent.MoreTasks(project.root, true)) }, enabled = available) { Text(s("More active tasks")) }
                            }
                            if (project.moreSettled) item {
                                TextButton({ send(Intent.MoreTasks(project.root, false)) }, enabled = available) { Text(s("More completed tasks")) }
                            }
                        }
                    }
                    if (state.moreProjects) item {
                        TextButton({ send(Intent.MoreProjects) }, enabled = available) { Text(s("More projects")) }
                    }
                } else {
                    if (list.rows.isEmpty() && available) item { Caption(s("No tasks here"), Modifier.padding(14.dp)) }
                    rows(list.rows)
                    if (list.more) item { TextButton({ arrange(Organize.More) }, enabled = available) { Text(s("More tasks")) } }
                }
            }
        }
    }
    if (choosing) WorkSheet(s("New task"), { choosing = false }) {
        start.forEach { project ->
            RowAction(project.name, Icons.Outlined.FolderOpen, project.root, enabled = available) {
                choosing = false; newTask(project)
            }
        }
    }
    val pending = form
    if (pending != null) OrganizationDialog(pending, peer.displayName(), { form = null }) {
        if (arrange(it)) form = null
    }
}

@Composable
internal fun SmallSpinner() = CircularProgressIndicator(Modifier.size(16.dp), color = ink.accent, strokeWidth = 2.dp)

@Composable
private fun OrderChoices(rows: List<TaskSummary>, choose: (OrganizationForm.Order) -> Unit) {
    for (pins in listOf(true, false)) {
        val group = rows.filter { it.pinned == pins }
        if (group.size > 1) Choice(s(if (pins) "Reorder pins" else "Reorder tasks"),
            if (pins) Icons.Outlined.PushPin else Icons.Outlined.FormatListNumbered) {
            choose(OrganizationForm.Order(group.map { it.id to it.title }, pins))
        }
    }
}

internal class TaskAge(private val locale: Locale) {
    private val relative = RelativeDateTimeFormatter.getInstance(
        ULocale.forLocale(locale), null, RelativeDateTimeFormatter.Style.SHORT, DisplayContext.CAPITALIZATION_NONE,
    )

    fun format(updatedMs: Long, now: Long): String {
        // A remote update can be newer than the list's minute tick, or the phone's clock.
        val elapsed = now - updatedMs
        fun ago(unit: RelativeUnit, interval: Long) =
            relative.format((elapsed / interval).toDouble(), RelativeDateTimeFormatter.Direction.LAST, unit)
        return when {
            elapsed < DateUtils.MINUTE_IN_MILLIS -> relative.format(
                RelativeDateTimeFormatter.Direction.PLAIN, RelativeDateTimeFormatter.AbsoluteUnit.NOW,
            )
            elapsed < DateUtils.HOUR_IN_MILLIS -> ago(RelativeUnit.MINUTES, DateUtils.MINUTE_IN_MILLIS)
            elapsed < DateUtils.DAY_IN_MILLIS -> ago(RelativeUnit.HOURS, DateUtils.HOUR_IN_MILLIS)
            elapsed < DateUtils.WEEK_IN_MILLIS -> ago(RelativeUnit.DAYS, DateUtils.DAY_IN_MILLIS)
            else -> dateLabel(updatedMs / 1000, locale)
        }
    }
}

@Composable
private fun TaskLine(
    task: TaskSummary, age: String, marker: ActivityKind?, project: Boolean, opening: Boolean,
    personal: Boolean, available: Boolean, unresolved: Boolean, modifier: Modifier,
    edit: (OrganizationForm) -> Unit, change: (TaskEdit) -> Unit, open: () -> Unit,
) {
    val large = LocalDensity.current.fontScale > 1.35f
    Row(modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).background(ink.sidebar)
        .clickable(enabled = available, onClick = open).testTag("open-task").heightIn(min = 49.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
        Column(Modifier.width(23.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
            when {
                opening -> SmallSpinner()
                task.archived -> Icon(Icons.Outlined.Archive, s("Archived"), Modifier.size(16.dp), tint = ink.quiet)
                task.waiting -> Icon(Icons.Outlined.PanTool, null, Modifier.size(16.dp), tint = ink.accent)
                task.working -> {
                    val working = s("Working")
                    Box(Modifier.semantics { contentDescription = working }) { Dot(ink.accent) }
                }
                marker == ActivityKind.COMPLETED -> Icon(Icons.Outlined.CheckCircle, s("Finished"), Modifier.size(16.dp), tint = ink.green)
                marker == ActivityKind.FAILED -> Icon(Icons.Outlined.Warning, s("Failed"), Modifier.size(16.dp), tint = MaterialTheme.colorScheme.error)
                task.settled -> Icon(Icons.Outlined.CheckCircle, s("Settled"), Modifier.size(16.dp), tint = ink.quiet)
            }
            if (task.pinned) Icon(Icons.Outlined.PushPin, s("Pinned"), Modifier.size(13.dp), tint = ink.quiet)
        }
        Column(Modifier.weight(1f).padding(vertical = 7.dp)) {
            if (project) Caption(task.project, lines = 1)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                AnimatedContent(task.title, transitionSpec = { fadeIn(tween(200)) togetherWith fadeOut(tween(115)) },
                    modifier = Modifier.weight(1f, fill = false), label = "Task title") { title ->
                    Text(title.ifEmpty { s("New task") }, style = if (task.waiting || marker != null) label else MaterialTheme.typography.bodyMedium,
                        fontSize = 16.sp, color = if (task.settled || task.archived) ink.quiet else ink.text,
                        maxLines = if (large) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis)
                }
                if (task.draft) Icon(Icons.Outlined.Edit, s("Draft"), Modifier.size(15.dp), tint = ink.quiet)
            }
            if (task.waiting) Text(s("Needs review"), style = small, color = ink.accent)
            if (large) Caption(age)
        }
        if (!large) Caption(age, lines = 1)
        if (personal || task.reopen != null) MoreMenu(s("More"), available) { close ->
            if (personal && !task.archived) Choice(s(if (task.pinned) "Unpin" else "Pin"), Icons.Outlined.PushPin) {
                close(); change(TaskEdit.Pin(!task.pinned))
            }
            if (personal && !unresolved) {
                Choice(s("Rename task"), Icons.Outlined.Edit) { close(); edit(OrganizationForm.Rename(task = task)) }
                if (task.archived || task.settled) Choice(s(if (task.archived) "Restore" else "Mark active"), Icons.Outlined.Unarchive) {
                    close(); change(TaskEdit.Activate)
                } else Choice(s("Mark settled"), Icons.Outlined.CheckCircle) { close(); change(TaskEdit.Settle) }
                if (!task.archived) Choice(s("Archive"), Icons.Outlined.Archive) { close(); change(TaskEdit.Archive) }
                if (task.reopen != null) Choice(s("Reopen project"), Icons.Outlined.FolderOpen) { close(); edit(OrganizationForm.Reopen(task)) }
                Choice(s("Delete task"), Icons.Outlined.Delete) { close(); edit(OrganizationForm.Remove(task)) }
            }
        }
    }
}

@Composable
private fun OrganizationDialog(form: OrganizationForm, host: String, close: () -> Unit, save: (Organize) -> Unit) {
    when (form) {
        is OrganizationForm.Rename -> {
            val project = form.project
            if (project != null) EditName(s("Rename project"), project.name, close) {
                save(Organize.Project(project.root, ProjectEdit.Rename(it)))
            } else form.task?.let { task ->
                EditName(s("Rename task"), task.title, close) { save(Organize.Task(task.id, TaskEdit.Rename(it))) }
            }
        }
        is OrganizationForm.Remove -> Confirm(s("Delete task?"),
            s("Permanently delete “%@” on %@? This removes its conversation for every connected device.", form.task.title, host),
            s("Delete"), close, true) { save(Organize.Task(form.task.id, TaskEdit.Delete(true))) }
        is OrganizationForm.Archive -> Confirm(s("Archive project?"),
            s("Archive all tasks in %@ on %@? Its folder and files will stay on the computer.", form.project.name, host),
            s("Archive project"), close, true) { save(Organize.Project(form.project.root, ProjectEdit.Archive(true))) }
        is OrganizationForm.Reopen -> form.task.reopen?.let { root ->
            Confirm(s("Reopen project?"),
                s("This adds %@ back to Projects and makes it the default folder for new tasks on %@. Its trust setting stays the same.", root, host),
                s("Reopen"), close) { save(Organize.Task(form.task.id, TaskEdit.ReopenProject(root))) }
        }
        is OrganizationForm.Order -> {
            val items = remember(form) { form.rows.toMutableStateList() }
            WorkSheet(s(when (form.pinned) { null -> "Reorder projects"; true -> "Reorder pins"; false -> "Reorder tasks" }), close, scroll = false) {
                LazyColumn(Modifier.fillMaxWidth().weight(1f, fill = false)) {
                    itemsIndexed(items, key = { _, it -> it.first }) { index, row ->
                        Row(Modifier.fillMaxWidth().animateItem(), verticalAlignment = Alignment.CenterVertically) {
                            Text(row.second, Modifier.weight(1f), maxLines = 2)
                            ToolButton(Icons.Outlined.KeyboardArrowUp, s("Move up"), enabled = index > 0) {
                                if (index in 1..items.lastIndex) items.add(index - 1, items.removeAt(index))
                            }
                            ToolButton(Icons.Outlined.KeyboardArrowDown, s("Move down"), enabled = index < items.lastIndex) {
                                if (index in 0 until items.lastIndex) items.add(index + 1, items.removeAt(index))
                            }
                        }
                    }
                }
                Primary(s("Save")) {
                    val ids = items.map { it.first }
                    save(form.pinned?.let { Organize.OrderTasks(ids, it) } ?: Organize.OrderProjects(ids))
                }
            }
        }
    }
}
