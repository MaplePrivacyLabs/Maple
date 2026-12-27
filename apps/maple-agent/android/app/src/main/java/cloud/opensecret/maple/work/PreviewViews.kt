package cloud.opensecret.maple.work

import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.io.File
import uniffi.maple_work_mobile.*

// A single huge text layout can exhaust a phone. Index in constant time
// and materialize only the visible slices, preserving surrogate pairs.
internal fun textPart(text: String, index: Int, size: Int = 4096): String {
    fun boundary(offset: Int): Int = when {
        offset >= text.length -> text.length
        offset > 0 && text[offset].isLowSurrogate() -> offset - 1
        else -> offset
    }
    return text.substring(boundary(index * size), boundary((index + 1) * size))
}

internal fun LazyListScope.textParts(text: String, heading: String? = null) {
    if (heading != null) item { SectionLabel(heading); Spacer(Modifier.height(9.dp)) }
    items((text.length + 4095) / 4096, contentType = { "chunk" }) { index ->
        Text(textPart(text, index), Modifier.fillMaxWidth().background(ink.code).padding(horizontal = 12.dp),
            fontFamily = Mono, style = small, color = ink.text)
    }
}

@Composable
internal fun FilePreview(id: ULong, local: Boolean) {
    val service = LocalWork.current.previews
    val current by service.current.collectAsStateWithLifecycle()
    val view = current
    val activity = LocalActivity.current
    val file = view.file
    var shareFailure by remember(id) { mutableStateOf(false) }
    val save = if (local) activity as? MainActivity else null
    val enabled = save != null && !LocalWork.current.exports.busy
    val previewable = view.text != null || view.type == "application/pdf" || view.type.startsWith("image/")
    fun share() {
        if (activity != null) shareFailure = !service.share(activity, view)
    }
    when {
        id != view.sequence -> SmallSpinner()
        view.failed -> Centered {
            Text(s("Couldn’t open this file"), style = label)
            if (!local) Caption(s("Check that it’s still available on the computer and hasn’t changed."))
        }
        file == null -> Centered {
            LinearProgressIndicator(progress = { view.progress })
            if (!local) Caption(s("Reading from computer…"))
        }
        else -> Column(Modifier.fillMaxSize().padding(bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(9.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(file.name, Modifier.weight(1f), maxLines = 2, overflow = TextOverflow.Ellipsis, style = label)
                if (local && previewable) {
                    ToolButton(Icons.Outlined.SaveAlt, s("Save a copy"), Modifier.testTag("save-copy"), enabled) {
                        save?.saveCopy(view)
                    }
                }
                if (!local || previewable) {
                    ToolButton(Icons.Outlined.Share, s("Share"), enabled = activity != null) { share() }
                }
            }
            if (shareFailure) Caption(s("Couldn’t share this file."))
            when {
                view.text != null -> SelectionContainer { LazyColumn { textParts(view.text) } }
                view.type == "application/pdf" || view.type.startsWith("image/") ->
                    ImagePreview(file, view.type == "application/pdf")
                local -> Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(24.dp),
                    verticalArrangement = Arrangement.spacedBy(14.dp, Alignment.CenterVertically),
                    horizontalAlignment = Alignment.CenterHorizontally) {
                    Icon(documentIcon(file.name), null, Modifier.size(60.dp), tint = ink.accent)
                    Text(s("File ready"), style = MaterialTheme.typography.titleLarge, color = ink.heading)
                    Caption(file.extension.uppercase() + " · " + LocalStrings.current.fileSize(file.length()))
                    Primary(s("Save a copy"), Modifier.testTag("save-copy"), enabled) { save?.saveCopy(view) }
                    OutlinedButton({ share() }, Modifier.fillMaxWidth().heightIn(min = 50.dp),
                        enabled = activity != null) {
                        Icon(Icons.Outlined.Share, null)
                        Spacer(Modifier.width(8.dp))
                        Text(s("Share"))
                    }
                }
                else -> Centered { Caption(s("Use Share to save or open this file.")) }
            }
        }
    }
}

@Composable
private fun ImagePreview(file: File, pdf: Boolean) {
    val context = LocalContext.current
    var page by remember(file) { mutableIntStateOf(0) }
    var count by remember(file) { mutableIntStateOf(0) }
    var ready by remember(file, page) { mutableStateOf<PageImage?>(null) }
    var loading by remember(file, page) { mutableStateOf(true) }
    LaunchedEffect(file, page) {
        ready = readPage(context, file, pdf, page)?.also { count = it.pages }
        loading = false
    }
    Column(Modifier.fillMaxSize()) {
        BoxWithConstraints(Modifier.fillMaxWidth().weight(1f).clipToBounds(), contentAlignment = Alignment.Center) {
            val shown = ready
            when {
                loading -> SmallSpinner()
                shown == null -> Caption(s("Use Share to save or open this file."))
                else -> {
                    var zoom by remember(shown) { mutableFloatStateOf(1f) }
                    var offset by remember(shown) { mutableStateOf(Offset.Zero) }
                    val width = constraints.maxWidth
                    val height = constraints.maxHeight
                    val gestures = rememberTransformableState { scale, pan, _ ->
                        zoom = (zoom * scale).coerceIn(1f, 5f)
                        val x = width * (zoom - 1) / 2
                        val y = height * (zoom - 1) / 2
                        offset = Offset((offset.x + pan.x).coerceIn(-x, x), (offset.y + pan.y).coerceIn(-y, y))
                    }
                    Image(shown.image.asImageBitmap(), file.name,
                        Modifier.fillMaxSize().graphicsLayer {
                            scaleX = zoom; scaleY = zoom; translationX = offset.x; translationY = offset.y
                        }.transformable(gestures).pointerInput(shown) {
                            detectTapGestures(onDoubleTap = { zoom = if (zoom > 1f) 1f else 2f; offset = Offset.Zero })
                        })
                }
            }
        }
        if (count > 1) Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically) {
            ToolButton(Icons.Outlined.ChevronLeft, s("Previous page"), enabled = page > 0) { page-- }
            Text("${page + 1} / $count", style = label)
            ToolButton(Icons.Outlined.ChevronRight, s("Next page"), enabled = page < count - 1) { page++ }
        }
    }
}

@Composable
internal fun FullOutput(id: ULong) {
    val current by LocalWork.current.previews.current.collectAsStateWithLifecycle()
    val view = current
    when {
        view.sequence != id || (!view.failed && view.report == null) -> Centered {
            SmallSpinner(); Caption(s("Loading full output…"))
        }
        view.failed -> Centered {
            Text(s("Full output unavailable"), style = label)
            Caption(s("Reopen the task if it changed. Full output is limited to 32 MiB."))
        }
        else -> ToolDetails(view.report)
    }
}

@Composable
internal fun actionStatus(value: String): String = when (value) {
    "running", "in_progress" -> s("Running")
    "waiting" -> s("Waiting")
    "pending" -> s("Pending")
    "completed" -> s("Completed")
    "failed" -> s("Failed")
    "cancelled", "canceled" -> s("Stopped")
    "denied" -> s("Denied")
    else -> value
}

@Composable
internal fun ToolDetails(report: ToolReport?) {
    if (report == null) { Caption(s("This action is no longer on the current page.")); return }
    val strings = LocalStrings.current
    fun LazyListScope.entries(key: String, values: List<String>) {
        if (values.isEmpty()) return
        item { SectionLabel(strings.text(key)); Spacer(Modifier.height(8.dp)) }
        values.forEach { value ->
            textParts(value)
            item { Spacer(Modifier.height(8.dp)) }
        }
    }
    SelectionContainer {
        LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 32.dp)) {
            item {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (!report.thinking && report.title.isNotBlank()) Text(report.title, style = label)
                    report.status?.let { Caption(actionStatus(it)) }
                    if (report.shortened) Caption(s("Shortened by the host"))
                    if (report.omittedImages > 0u) Caption(if (report.omittedImages == 1u) s("The host omitted a tool image.")
                        else s("The host omitted %u tool images.", report.omittedImages))
                }
            }
            report.delegation?.let { child ->
                item {
                    SectionLabel(s("Agent"))
                    InfoBlock {
                        Detail(child.provider, actionStatus(child.status))
                        child.model?.let { Text(modelName(it)) }
                        if (child.turns > 0u) Caption(if (child.turns == 1u) s("1 turn") else s("%u turns", child.turns))
                    }
                }
                if (child.text.isNotEmpty()) textParts(child.text, strings.text("Agent report"))
                child.error?.let { textParts(it, strings.text("Failed")) }
                entries("Commands", child.commands)
                entries("Files", child.files)
                entries("Checklist", child.todos)
                entries("Tools", child.tools)
            }
            entries("Tools", report.operations)
            report.input?.let { textParts(it, strings.text("Input")) }
            val result = report.result
            if (result != null) textParts(result, strings.text(if (report.thinking) "Thinking" else "Result"))
            else if (report.thinking) item { Caption(s("No thinking text was recorded.")) }
        }
    }
}
