package cloud.opensecret.maple.work

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import androidx.activity.compose.LocalActivity
import androidx.core.net.toUri
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.*
import androidx.compose.ui.text.font.*
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.net.URI
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import uniffi.maple_work_mobile.*

internal fun TranscriptRow.displayed() = if (more) text.removeSuffix("\n") else text

internal fun externalLink(value: String): Uri? {
    if (value.length > 2048 || value.any { it.isWhitespace() || it.isISOControl() || it in '\u202A'..'\u202E' || it in '\u2066'..'\u2069' }) return null
    val checked = runCatching { URI(value) }.getOrNull() ?: return null
    if (checked.scheme?.lowercase() !in setOf("https", "http") || checked.userInfo != null || checked.host.isNullOrEmpty()) return null
    return value.toUri().takeIf { it.host == checked.host && it.userInfo == null }
}

@Composable
internal fun CopyAction(title: String, modifier: Modifier = Modifier, content: () -> String) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var copied by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    ToolButton(if (copied) Icons.Outlined.Check else Icons.Outlined.ContentCopy, title, modifier,
        enabled = !copied) {
        val text = content()
        failed = !runCatching {
            // Leave headroom in Android's Binder buffer. Don't silently
            // truncate a message, especially commands copied from code.
            require(text.length <= 240_000)
            val clip = ClipData.newPlainText(title, text)
            clip.description.extras = PersistableBundle().apply {
                putBoolean(if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE
                    else "android.content.extra.IS_SENSITIVE", true)
            }
            context.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        }.isSuccess
        if (!failed) {
            copied = true
            scope.launch { delay(1300); copied = false }
        }
    }
    if (failed) AlertDialog(onDismissRequest = { failed = false },
        text = { Text(s("Couldn’t copy this text. Select a smaller section and try again.")) },
        confirmButton = { TextButton({ failed = false }) { Text(s("Done")) } })
}

@Composable
internal fun RichReply(row: TranscriptRow, rows: List<TranscriptRow>, state: WorkState? = null) {
    val blocks = row.blocks
    if (blocks == null) {
        SelectionContainer { Text(row.displayed(), color = ink.text) }
        return
    }
    val activity = LocalActivity.current
    var destination by remember { mutableStateOf<Uri?>(null) }
    var failed by remember { mutableStateOf(false) }
    var missing by remember { mutableStateOf(false) }
    val local = if (state?.phone != null) LocalWork.current else null
    val current by rememberUpdatedState(state)
    val choose = remember(local) { { url: Uri ->
        if (url.scheme == "maple-file") {
            val view = current
            val chat = view?.chat
            val file = view?.phone?.documents?.singleOrNull { "maple-file://chat/" + it.id == url.toString() }
            if (local != null && view != null && chat != null && file != null) {
                local.dispatch(view, uniffi.maple_work_mobile.Intent.OpenPhoneFile(chat.id, file.id))
            } else missing = true
        } else destination = url
        Unit
    } }
    if (missing) AlertDialog(onDismissRequest = { missing = false },
        text = { Text(s("This file is no longer in this chat.")) },
        confirmButton = { TextButton({ missing = false }) { Text(s("OK")) } })
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(11.dp)) {
        var index = 0
        while (index < blocks.size) {
            val block = blocks[index]
            when (val style = block.style) {
                is BlockStyle.Table -> {
                    var end = index + 1
                    while (end < blocks.size && (blocks[end].style as? BlockStyle.Table)?.header == false) end++
                    ReplyTable(blocks.subList(index, end), choose)
                    index = end
                    continue
                }
                is BlockStyle.Code -> CodeBlock(row, rows, block, style)
                BlockStyle.Rule -> HorizontalDivider(color = ink.border)
                else -> {
                    val file = state?.phone?.let { standaloneFile(block, it) }
                    if (state != null && file != null) FileChip(file, row.id, state)
                    else Paragraph(block, choose)
                }
            }
            index++
        }
    }
    destination?.let { url ->
        Confirm(s("Open web link?"), url.toString(), s("Open"), { destination = null }) {
            destination = null
            try {
                if (activity == null) failed = true else activity.startActivity(Intent(Intent.ACTION_VIEW, url)
                    .addCategory(Intent.CATEGORY_BROWSABLE))
            } catch (_: ActivityNotFoundException) {
                failed = true
            } catch (_: SecurityException) { failed = true }
        }
    }
    if (failed) AlertDialog(onDismissRequest = { failed = false }, text = { Text(s("Couldn’t open this link.")) },
        confirmButton = { TextButton({ failed = false }) { Text(s("Done")) } })
}

@Composable
private fun styled(spans: List<RichSpan>, choose: (Uri) -> Unit): AnnotatedString {
    val colors = ink
    return remember(spans, colors, choose) {
        buildAnnotatedString {
            for (part in spans) {
                val url = part.link?.let { target ->
                    if (target.startsWith("maple-file://chat/")) target.toUri() else externalLink(target)
                }
                val decoration = buildList {
                    if (part.strike) add(TextDecoration.LineThrough)
                    if (url != null) add(TextDecoration.Underline)
                }
                withStyle(SpanStyle(
                    fontWeight = if (part.bold) FontWeight.Bold else null,
                    fontStyle = if (part.italic) FontStyle.Italic else null,
                    fontFamily = if (part.mono) Mono else null,
                    background = if (part.mono) colors.bubble else Color.Unspecified,
                    color = if (url != null) colors.accent else Color.Unspecified,
                    textDecoration = decoration.takeIf { it.isNotEmpty() }?.let { TextDecoration.combine(it) },
                )) {
                    if (url == null) append(part.text)
                    else withLink(LinkAnnotation.Clickable(url.toString(), linkInteractionListener = { choose(url) })) {
                        append(part.text)
                    }
                }
            }
        }
    }
}

// A filename on its own line gets a full-size tap target. Keep inline links
// and descriptive labels in the text.
private fun standaloneFile(block: RichBlock, phone: PhoneState): FileReference? {
    if (block.style != BlockStyle.Paragraph || block.quote) return null
    val span = block.spans.singleOrNull() ?: return null
    val link = span.link ?: return null
    val file = phone.documents.firstOrNull { link == "maple-file://chat/" + it.id && span.text == it.name }
        ?: return null
    return FileReference(file.id, file.name, file.size, null)
}

@Composable
private fun Paragraph(block: RichBlock, choose: (Uri) -> Unit) {
    val indent = (block.indent.toInt() - 1).coerceIn(0, 6) * 12
    val heading = block.style as? BlockStyle.Heading
    val fontSize = when (heading?.level?.toInt()) { 1 -> 24; 2 -> 21; 3 -> 19; else -> 16 }
    Row(Modifier.fillMaxWidth().height(IntrinsicSize.Min).padding(start = indent.dp),
        horizontalArrangement = Arrangement.spacedBy(9.dp)) {
        if (block.quote) Box(Modifier.width(3.dp).fillMaxHeight().background(ink.accent, RoundedCornerShape(2.dp)))
        block.marker?.let { Text(it, color = ink.quiet) }
        SelectionContainer(Modifier.weight(1f)) {
            Text(styled(block.spans, choose), color = if (heading != null) ink.heading else ink.text,
                fontSize = fontSize.sp, lineHeight = (fontSize + 8).sp,
                fontWeight = if (heading != null) FontWeight.SemiBold else FontWeight.Normal)
        }
    }
}

// Visual line wrapping and the final display newline must not change
// source text, even when the Rust renderer split a code fence across rows.
internal fun List<TranscriptRow>.codeText(row: TranscriptRow, style: BlockStyle.Code) = buildString {
    for (piece in this@codeText) {
        if (piece.id != row.id || piece.kind != row.kind) continue
        for (section in piece.blocks.orEmpty()) {
            if (section.style == style) section.spans.forEach { append(it.text) }
        }
    }
}

@Composable
private fun CodeBlock(row: TranscriptRow, rows: List<TranscriptRow>, block: RichBlock, style: BlockStyle.Code) {
    val body = remember(block) { block.spans.joinToString("") { it.text }.removeSuffix("\n") }
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(13.dp)).background(ink.code)) {
        if (style.start >= row.offset) {
            Row(Modifier.fillMaxWidth().padding(start = 14.dp), verticalAlignment = Alignment.CenterVertically) {
                Caption(style.language.ifBlank { s("Code") }, Modifier.weight(1f), lines = 1)
                CopyAction(s("Copy code")) { rows.codeText(row, style) }
            }
            HorizontalDivider(color = ink.border)
        }
        SelectionContainer {
            Text(body, Modifier.fillMaxWidth().padding(14.dp),
                fontFamily = Mono, color = ink.text, fontSize = 14.sp, lineHeight = 21.sp)
        }
    }
}

@Composable
private fun ReplyTable(blocks: List<RichBlock>, choose: (Uri) -> Unit) {
    val cols = (blocks.first().style as BlockStyle.Table).columns.toInt()
    if (cols <= 0) return
    val cells = remember(blocks) { blocks.map { block -> block.spans.groupBy { it.column.toInt() } } }
    val widths = remember(cells, cols) {
        List(cols) { i ->
            val length = cells.maxOf { row -> row[i]?.sumOf { it.text.length } ?: 0 }
            (length.coerceIn(4, 28) * 8 + 23).toFloat()
        }
    }
    BoxWithConstraints(Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp))
        .border(1.dp, ink.border, RoundedCornerShape(12.dp))) {
        val scale = (maxWidth.value / widths.sum()).coerceIn(.68f, 1.8f)
        SelectionContainer {
            Column(Modifier.horizontalScroll(rememberScrollState())) {
                blocks.forEachIndexed { index, block ->
                    val header = (block.style as BlockStyle.Table).header
                    if (index > 0) HorizontalDivider(color = ink.border, modifier = Modifier.width((widths.sum() * scale).dp))
                    Row(Modifier.background(if (header) ink.tray else ink.paper)) {
                        for (col in 0 until cols) Text(styled(cells[index][col].orEmpty(), choose),
                            Modifier.width((widths[col] * scale).dp).padding(horizontal = 10.dp, vertical = 9.dp),
                            style = if (header) label else MaterialTheme.typography.bodyMedium,
                            color = if (header) ink.heading else ink.text)
                    }
                }
            }
        }
    }
}
