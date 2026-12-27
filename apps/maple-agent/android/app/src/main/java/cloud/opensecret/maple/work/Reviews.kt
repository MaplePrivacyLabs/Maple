package cloud.opensecret.maple.work

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.*
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

@Composable
internal fun QueuePage(state: WorkState, chat: Chat, dismiss: () -> Unit) {
    val work = LocalWork.current
    PanelPage(s("Queued messages"), state.busy, dismiss, editing = chat.editing != null) {
        LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(12.dp),
            contentPadding = PaddingValues(bottom = 32.dp)) {
            item { Status(state) }
            if (chat.queued.isEmpty()) item { Caption(s("No messages waiting")) }
            items(chat.queued, key = { it.id }) { item ->
                val enabled = !state.busy && !state.unresolved && chat.editing == null
                Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
                    if (chat.editing == item.id) {
                        val focus = remember { FocusRequester() }
                        var replacement by remember(item.id) { mutableStateOf(item.text) }
                        if (!item.preview) {
                            OutlinedTextField(replacement, { replacement = it }, maxLines = 5, minLines = 2,
                                modifier = Modifier.fillMaxWidth().testTag("edit-message").focusRequester(focus),
                                label = { Text(s("Edit message")) })
                            LaunchedEffect(item.id) { focus.requestFocus() }
                            Caption(s(if (chat.run == null) "Saving will start a new turn with the waiting messages."
                                else "The queue is paused while you edit. Leaving the app cancels the edit."))
                        } else Caption(s("Preview only"))
                        FlowRow {
                            TextButton({ work.dispatch(state, Intent.EndEdit(item.id)) },
                                Modifier.testTag("cancel-queued-edit"), enabled = !state.busy) { Text(s("Cancel")) }
                            if (!item.preview) Button({
                                work.dispatch(state, Intent.EditQueued(item.id, chat.queueRevision, replacement))
                            }, Modifier.testTag("save-queued"),
                                enabled = !state.busy && chat.canSend && replacement.isNotBlank()) {
                                Text(s(if (chat.run == null) "Save and send" else "Save"))
                            }
                        }
                    } else {
                        Text(item.text)
                        if (item.preview) Caption(s("Preview only"))
                        FlowRow {
                            if (chat.canSend) {
                                TextButton({ work.dispatch(state, Intent.BeginEdit(item.id, chat.queueRevision)) },
                                    Modifier.testTag("edit-queued"), enabled) { Text(s("Edit")) }
                                chat.run?.let { run ->
                                    TextButton({ work.dispatch(state, Intent.SteerQueued(item.id, run, chat.queueRevision)) },
                                        Modifier.testTag("steer-queued"), enabled) { Text(s("Steer")) }
                                }
                            }
                            TextButton({ work.dispatch(state, Intent.RemoveQueued(item.id, chat.queueRevision)) },
                                Modifier.testTag("remove-queued"), enabled,
                                colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                                Text(s("Remove"))
                            }
                        }
                    }
                    if (item.attachments) Caption(s("Includes attachments"))
                    HorizontalDivider(color = ink.border)
                }
            }
        }
    }
}

private fun Approval.explanation(phone: Boolean) = when (reason) {
    "secrets" -> "This reads secrets or credentials."
    "secretsLeaving" -> if (phone) "This could send secrets off this phone." else "This could send secrets off this computer."
    "shareResult" -> if (phone) "Send this result to the model?" else "Tool"
    "sendsOut" -> if (phone) "Maple will send this request to the web." else "This sends or publishes something outside this computer."
    "remoteCode" -> "This runs code from the network."
    "rewritesHistory" -> "This rewrites shared version-control history."
    "discardsWork" -> "This throws away uncommitted work."
    "disablesSafeguards" -> "This turns off a safety check."
    "destructive" -> "This could destroy data that can’t be recovered."
    "changesProject" -> "This changes files in the project."
    "changesOutsideProject" -> "This changes something outside the project."
    "uncertain" -> "Maple isn’t sure this is safe to run."
    "tooLong" -> "This action is too long for Maple to check."
    else -> "Maple couldn’t check this action."
}

private fun LazyListScope.approval(state: WorkState, id: String, prompt: Approval) {
    item {
        Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
            val phone = state.phone != null
            SectionTitle(s(prompt.explanation(phone)))
            Caption(s("Tool"))
            Text(when {
                phone && prompt.tool == "python" -> "Python"
                phone && prompt.tool == "web_search" -> s("Web search")
                phone && prompt.tool == "open_url" -> s("Open web link")
                else -> prompt.tool
            }, style = label)
            if (!phone) prompt.mode?.let { Caption(s("Task access")); Text(s(it.message()), style = label) }
            prompt.subagent?.let { Caption(s("Subagent")); Text(it, style = label) }
            Spacer(Modifier.height(5.dp))
        }
    }
    textParts(prompt.action)
    // Keep the actual decision below the proposed contents. Never present
    // an Allow button for a request the host couldn't fully disclose.
    val proposed = prompt.proposedWrite
    if (proposed != null) {
        if (proposed.isEmpty()) item { Text(s("This would write an empty file.")) }
        else {
            item { SectionLabel(s("Proposed file contents")) }
            textParts(proposed)
        }
    } else if (!prompt.canAllow && state.phone == null) {
        item { Caption(s("Open this request on the computer to see the complete action.")) }
    } else if (prompt.tool == "write") {
        item { Caption(s("This is the action summary from the computer. A file path doesn’t show the contents being written.")) }
    }
    item {
        val work = LocalWork.current
        val result = state.phone != null && prompt.reason == "shareResult" && prompt.tool == "python"
        var more by remember(id) { mutableStateOf(false) }
        if (result) {
            Caption(s("Python ran on this phone. Allowing adds the text above to this conversation and sends it to Maple."))
            if (prompt.canAllow) {
                Row(Modifier.fillMaxWidth().padding(top = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(s("Allow more results for this reply"), Modifier.weight(1f), style = label)
                    Switch(more, { more = it }, Modifier.testTag("allow-more-results"), enabled = !state.busy)
                }
                Caption(s("Up to 8 KiB of additional results may include file contents. Web requests still need approval."))
            }
        }
        Row(Modifier.fillMaxWidth().padding(top = 16.dp), horizontalArrangement = Arrangement.spacedBy(14.dp)) {
            OutlinedButton({ work.dispatch(state, Intent.Decide(id, false)) },
                Modifier.weight(1f).heightIn(min = 52.dp).testTag("deny"), enabled = !state.busy,
                colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                Text(s("Deny"))
            }
            if (prompt.canAllow) Primary(if (more) s("Allow for this reply") else s("Allow once"),
                Modifier.weight(1f).testTag("allow-once"), enabled = !state.busy) {
                work.dispatch(state, if (result && more) Intent.AllowPhoneResults(id) else Intent.Decide(id, true))
            }
        }
    }
}

internal data class Response(val picks: List<String> = emptyList(), val extra: String = "") {
    fun pick(label: String, multiple: Boolean): Response = when {
        label in picks -> copy(picks = picks - label)
        multiple -> copy(picks = picks + label)
        else -> Response(listOf(label))
    }
    fun write(value: String, multiple: Boolean) =
        if (multiple || value.isEmpty()) copy(extra = value) else Response(extra = value)

    fun answers() = if (extra.isBlank() || extra in picks) picks else picks + extra
}

@Composable
private fun Question(card: QuestionCard, response: Response, enabled: Boolean, change: (Response) -> Unit) {
    val focus = LocalFocusManager.current
    Column(Modifier.padding(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        if (card.header.isNotEmpty()) Caption(card.header)
        Text(card.prompt, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium)
        for (option in card.options) {
            val selected = option.label in response.picks
            Surface(
                onClick = { focus.clearFocus(); change(response.pick(option.label, card.multiple)) },
                enabled = enabled, shape = RoundedCornerShape(16.dp),
                modifier = Modifier.fillMaxWidth().semantics { this.selected = selected },
                color = if (selected) ink.iconTile else ink.paper,
                border = BorderStroke(1.dp, if (selected) ink.accent else ink.border),
            ) {
                Row(Modifier.padding(14.dp), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    if (card.multiple) Checkbox(selected, null, enabled = enabled)
                    else RadioButton(selected, null, enabled = enabled)
                    Column {
                        Text(option.label, style = label)
                        if (option.detail.isNotEmpty()) Caption(option.detail)
                    }
                }
            }
        }
        OutlinedTextField(response.extra, { change(response.write(it, card.multiple)) },
            modifier = Modifier.fillMaxWidth().testTag("custom-answer"), label = { Text(s("Your own answer")) },
            enabled = enabled, maxLines = 5, shape = RoundedCornerShape(16.dp))
    }
}

@Composable
internal fun ReviewPage(state: WorkState, chat: Chat, review: Review, dismiss: () -> Unit) {
    val work = LocalWork.current
    val kind = review.kind
    val responses = remember(review.id, kind) { mutableStateMapOf<Int, Response>() }
    PanelPage(s("Review request"), state.busy, dismiss) {
        LazyColumn(Modifier.fillMaxSize().testTag("request"), contentPadding = PaddingValues(bottom = 38.dp)) {
            item {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (state.phone != null) Caption(s("This phone"))
                    else state.selected?.let { Caption(it.name + " · " + it.suffix) }
                    if (chat.title.isNotEmpty()) Text(chat.title, style = label)
                    HorizontalDivider(color = ink.border)
                    Status(state)
                }
            }
            when (kind) {
                is ReviewKind.Permission -> approval(state, review.id, kind.prompt)
                is ReviewKind.Questions -> {
                    itemsIndexed(kind.cards) { index, card ->
                        Question(card, responses[index] ?: Response(), !state.busy) { responses[index] = it }
                    }
                    item {
                        val answers = kind.cards.indices.map { responses[it]?.answers().orEmpty() }
                        Primary(s("Submit answer"), Modifier.testTag("submit-answer"),
                            enabled = !state.busy && answers.isNotEmpty() && answers.none { it.isEmpty() }) {
                            work.dispatch(state, Intent.Answer(review.id, answers))
                        }
                        TextButton({ work.dispatch(state, Intent.SkipQuestion(review.id)) },
                            Modifier.fillMaxWidth().testTag("skip-question"), enabled = !state.busy) {
                            Text(s("Skip question"))
                        }
                    }
                }
                ReviewKind.Unsupported -> item { Text(s("Open this request on the computer to see more details.")) }
            }
        }
    }
}
