package cloud.opensecret.maple.work

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@Composable
internal fun Header(
    title: String? = null,
    up: (() -> Unit)? = null,
    trailing: @Composable RowScope.() -> Unit = {},
) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = 56.dp).padding(horizontal = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (up != null) ToolButton(Icons.AutoMirrored.Outlined.ArrowBack, s("Back"), action = up)
        else Spacer(Modifier.width(12.dp))
        Box(Modifier.weight(1f)) {
            if (title == null) MapleLogo(88)
            else Text(title, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        trailing()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun WorkSheet(
    title: String,
    dismiss: () -> Unit,
    scroll: Boolean = true,
    content: @Composable ColumnScope.() -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = dismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = ink.paper, contentColor = ink.text, dragHandle = null,
    ) {
        Column(Modifier.fillMaxWidth().imePadding().navigationBarsPadding()) {
            Row(
                Modifier.fillMaxWidth().padding(start = 22.dp, end = 6.dp, top = 8.dp, bottom = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(title, Modifier.weight(1f), style = MaterialTheme.typography.titleMedium, color = ink.heading)
                ToolButton(Icons.Outlined.Close, s("Close"), action = dismiss)
            }
            Column(
                Modifier.fillMaxWidth().then(if (scroll) Modifier.verticalScroll(rememberScrollState()) else Modifier)
                    .padding(start = 20.dp, end = 20.dp, bottom = 20.dp),
                verticalArrangement = Arrangement.spacedBy(9.dp), content = content,
            )
        }
    }
}

@Composable
internal fun RowAction(
    title: String, icon: ImageVector? = null, caption: String? = null,
    enabled: Boolean = true, danger: Boolean = false, end: @Composable () -> Unit = {},
    action: () -> Unit,
) {
    val color = when {
        !enabled -> ink.quiet.copy(alpha = .55f)
        danger -> MaterialTheme.colorScheme.error
        else -> ink.heading
    }
    Surface(
        onClick = action, modifier = Modifier.fillMaxWidth(), enabled = enabled,
        shape = RoundedCornerShape(16.dp), color = ink.sidebar,
    ) {
        Row(
            Modifier.heightIn(min = 54.dp).padding(horizontal = 14.dp, vertical = 11.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically,
        ) {
            if (icon != null) Icon(icon, null, Modifier.size(21.dp), tint = color)
            Column(Modifier.weight(1f)) {
                Text(title, style = label, color = color)
                if (!caption.isNullOrEmpty()) Caption(caption)
            }
            end()
        }
    }
}

@Composable
internal fun Confirm(
    title: String, message: String, action: String,
    cancel: () -> Unit, danger: Boolean = false, confirm: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = cancel, title = { Text(title) }, text = { Text(message) },
        confirmButton = {
            TextButton(onClick = confirm) {
                Text(action, color = if (danger) MaterialTheme.colorScheme.error else ink.accent)
            }
        },
        dismissButton = { TextButton(onClick = cancel) { Text(s("Cancel")) } },
    )
}

@Composable
internal fun EditName(title: String, initial: String, dismiss: () -> Unit, save: (String) -> Unit) {
    var input by remember { mutableStateOf(initial) }
    AlertDialog(
        onDismissRequest = dismiss, title = { Text(title) },
        text = { WorkField(input, { input = it }, title, submit = { save(input.trim()) }) },
        confirmButton = { TextButton({ save(input.trim()) }) { Text(s("Save")) } },
        dismissButton = { TextButton(onClick = dismiss) { Text(s("Cancel")) } },
    )
}

@Composable
internal fun MoreMenu(
    name: String = s("More"), enabled: Boolean = true,
    content: @Composable ColumnScope.(close: () -> Unit) -> Unit,
) {
    var expanded by remember { mutableStateOf(false) }
    Box {
        ToolButton(Icons.Outlined.MoreHoriz, name, enabled = enabled) { expanded = true }
        DropdownMenu(expanded, { expanded = false }) {
            content { expanded = false }
        }
    }
}

@Composable
internal fun Choice(
    title: String, icon: ImageVector? = null, enabled: Boolean = true,
    checked: Boolean = false, action: () -> Unit,
) {
    DropdownMenuItem(
        text = { Text(title) }, leadingIcon = if (icon != null) ({ Icon(icon, null) }) else null,
        trailingIcon = if (checked) ({ Icon(Icons.Outlined.Check, null, tint = ink.accent) }) else null,
        enabled = enabled, onClick = action,
    )
}
