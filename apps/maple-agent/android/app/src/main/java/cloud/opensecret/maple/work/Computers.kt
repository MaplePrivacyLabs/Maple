package cloud.opensecret.maple.work

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.input.*
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.maple_work_mobile.*

@Composable
internal fun Peer.displayName() = name.ifBlank { s("Saved computer") }

@Composable
internal fun Computers(
    state: WorkState, activity: @Composable () -> Unit, settings: () -> Unit, forget: (Peer) -> Unit,
) {
    val work = LocalWork.current
    val paired = state.computers.any { it.pairing == PairState.PAIRED }
    var pair by remember { mutableStateOf<Peer?>(null) }
    var rename by remember { mutableStateOf<Peer?>(null) }
    var query by remember { mutableStateOf(state.matches?.text.orEmpty()) }
    Column(Modifier.fillMaxSize().background(ink.sidebar)) {
        Box(Modifier.fillMaxWidth().heightIn(min = 62.dp).padding(horizontal = 12.dp), contentAlignment = Alignment.Center) {
            MapleLogo()
            ToolButton(Icons.Outlined.Settings, s("Settings"), Modifier.align(Alignment.CenterStart)) { settings() }
            if (paired) Box(Modifier.align(Alignment.CenterEnd)) { activity() }
        }
        LazyColumn(
            Modifier.fillMaxWidth().weight(1f), contentPadding = PaddingValues(18.dp, 10.dp, 18.dp, 42.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (!paired) item { Guide() } else item { ScreenTitle(s("Computers")) }
            val account = state.account
            val service = account?.services
            if (service != null && !account.verified && account.email != null) {
                item { VerifyEmail(service, state.busy) { work.dispatch(state, Intent.Discover) } }
            }
            if (state.issue != Issue.VerifyEmail || service == null) item { Status(state) }
            if (paired && (state.connected.isNotEmpty() || state.matches != null)) {
                item {
                    SearchField(query, s("Search connected computers"), !state.busy, { query = it }) {
                        work.dispatch(state, Intent.Find(it, null))
                    }
                }
            }
            state.matches?.let { results ->
                item { Caption(if (results.hosts.isEmpty()) s("No computers are connected.")
                    else s("Results for “%@” from connected computers.", results.text)) }
                results.hosts.forEach { result ->
                    val id = result.peer.endpoint
                    item { SectionTitle(result.peer.displayName()) }
                    if (result.failed || result.tasks.isEmpty()) item {
                        Caption(s(if (result.failed) "This computer didn’t return results." else "No matching tasks"))
                    }
                    items(result.tasks, key = { "match:$id:${it.id}" }) { task ->
                        RowAction(task.title, caption = task.project, enabled = !state.busy && id in state.connected) {
                            work.dispatch(state, Intent.OpenMatch(id, task.id))
                        }
                    }
                    if (result.more) item {
                        TextButton({ work.dispatch(state, Intent.Find(results.text, id)) }, enabled = !state.busy) {
                            Text(s("More tasks"))
                        }
                    }
                }
            }
            if (state.computers.isEmpty() && !state.busy) item {
                Surface(shape = RoundedCornerShape(18.dp), color = ink.surface) {
                    Caption(s("No computers found"), Modifier.fillMaxWidth().padding(20.dp))
                }
            }
            items(state.computers, key = { it.endpoint }) { peer ->
                val unread = state.activity.count { it.unread && it.endpoint == peer.endpoint }
                val available = !state.busy && peer.listed
                val connect = {
                    if (peer.pairing == PairState.NEW) pair = peer else work.dispatch(state, Intent.Connect(peer.endpoint))
                    Unit
                }
                Surface(color = ink.surface, shape = RoundedCornerShape(21.dp)) {
                    Row(
                        Modifier.fillMaxWidth().clickable(enabled = available, onClick = connect)
                            .padding(start = 16.dp, end = 7.dp, top = 13.dp, bottom = 13.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(peer.displayName(), style = label)
                            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                if (peer.endpoint in state.connected) Dot(ink.green)
                                Text(peer.suffix, style = small, fontFamily = Mono, color = ink.quiet)
                            }
                            if (unread > 0) Text(s("%lld unread", unread), style = small, color = ink.accent)
                        }
                        if (peer.listed) {
                            FilledTonalButton(connect, enabled = available) {
                                Text(s(when (peer.pairing) {
                                    PairState.NEW -> "Pair"
                                    PairState.PAIRED -> "Open"
                                    PairState.PENDING -> "Finish pairing"
                                }))
                            }
                        } else Caption(s("Offline"))
                        if (peer.pairing != PairState.NEW) MoreMenu(s("Manage computer"), !state.busy) { close ->
                            Choice(s("Nickname"), Icons.Outlined.Edit) { close(); rename = peer }
                            Choice(s("Forget computer"), Icons.Outlined.LinkOff) { close(); forget(peer) }
                        }
                    }
                }
            }
            item {
                Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                    TextButton({ work.dispatch(state, Intent.Discover) }, enabled = !state.busy) {
                        if (state.busy) CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                        else Icon(Icons.Outlined.Refresh, null)
                        Spacer(Modifier.width(8.dp))
                        Text(s("Find computers"))
                    }
                }
            }
        }
    }
    pair?.let { peer ->
        Pairing(peer, { pair = null }) { code ->
            if (work.dispatch(state, Intent.Pair(peer.endpoint, code))) pair = null
        }
    }
    rename?.let { peer ->
        EditName(s("Computer nickname"), peer.name, { rename = null }) {
            if (work.dispatch(state, Intent.Nickname(peer.endpoint, it))) rename = null
        }
    }
}

@Composable
private fun Guide() {
    Column(
        Modifier.fillMaxWidth().padding(top = 36.dp, bottom = 12.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp), horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box(Modifier.size(152.dp, 103.dp).clearAndSetSemantics {}) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Row(Modifier.size(130.dp, 77.dp).border(2.dp, ink.display, RoundedCornerShape(9.dp)).padding(4.dp)) {
                    Column(Modifier.width(40.dp).fillMaxHeight().background(ink.tray).padding(5.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        MapleLogo(28)
                        for (w in listOf(26, 22, 25)) Box(Modifier.size(w.dp, 2.dp).background(ink.quiet.copy(.32f), CircleShape))
                    }
                    Box(Modifier.weight(1f).fillMaxHeight(), contentAlignment = Alignment.Center) { MapleLogo(18, true) }
                }
                Box(Modifier.size(16.dp, 9.dp).background(ink.display))
                Box(Modifier.size(40.dp, 3.dp).background(ink.display))
            }
            Column(
                Modifier.align(Alignment.BottomEnd).size(39.dp, 74.dp).background(ink.surface, RoundedCornerShape(10.dp))
                    .border(2.dp, ink.display, RoundedCornerShape(10.dp)).padding(6.dp),
                verticalArrangement = Arrangement.SpaceBetween, horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Box(Modifier.size(13.dp, 3.dp).background(ink.display, CircleShape))
                Icon(androidx.compose.ui.res.painterResource(R.drawable.maple_mark), null, Modifier.size(17.dp), tint = Maple)
                Box(Modifier.size(14.dp, 2.dp).background(ink.display, CircleShape))
            }
        }
        Text(s("Connect a computer"), fontFamily = Display, fontSize = 29.sp, lineHeight = 35.sp,
            color = ink.display, textAlign = TextAlign.Center)
        Text(
            s(if (BuildConfig.FLAVOR == "dev")
                "Sign in to Maple Work Dev on your computer with the same Dev account. In Settings, open Remote computers and turn on remote access."
            else "Sign in to Maple Work with the same account on your Mac. In Settings, open Remote computers and turn on remote access."),
            style = MaterialTheme.typography.bodyMedium, textAlign = TextAlign.Center, color = ink.quiet,
        )
    }
}

internal fun pairingCode(raw: String): String? {
    val text = raw.trim().let { if (it.length == 9 && it[4] == '-') it.removeRange(4, 5) else it }
    return text.takeIf { it.length <= 8 && it.all { ch -> ch in 'a'..'z' || ch in 'A'..'Z' || ch in '2'..'7' } }?.uppercase()
}

@Composable
private fun Pairing(peer: Peer, close: () -> Unit, submit: (String) -> Unit) {
    var digits by remember(peer.endpoint) { mutableStateOf("") }
    val focus = remember { FocusRequester() }
    val description = s("Pairing code")
    WorkSheet(s("Pair this phone"), close) {
        Text(peer.displayName() + " · " + peer.suffix, style = label)
        Caption(s("On this computer, open Remote computers and choose Show pairing code. Each code works once."))
        BasicTextField(
            digits, { pairingCode(it)?.let { code -> digits = code } },
            modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp).focusRequester(focus)
                .testTag("pairing-code").semantics { contentDescription = description; password() },
            singleLine = true, visualTransformation = PasswordVisualTransformation(),
            keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Characters,
                autoCorrectEnabled = false, keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { if (digits.length == 8) submit(digits) }),
            decorationBox = { inner ->
                Box {
                    Box(Modifier.size(1.dp)) { inner() }
                    Row(Modifier.fillMaxWidth().background(ink.paper).clearAndSetSemantics {},
                        horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                        repeat(8) { index ->
                            if (index == 4) Spacer(Modifier.width(4.dp))
                            val active = digits.length == index
                            Box(Modifier.weight(1f).height(52.dp).border(if (active) 2.dp else 1.dp,
                                if (active) Maple else ink.border, RoundedCornerShape(10.dp)),
                                contentAlignment = Alignment.Center) {
                                Text(digits.getOrNull(index)?.toString().orEmpty(), fontFamily = Mono, fontSize = 19.sp)
                            }
                        }
                    }
                }
            },
        )
        Primary(s("Pair"), enabled = digits.length == 8) { submit(digits) }
        LaunchedEffect(Unit) { focus.requestFocus() }
    }
}

@Composable
internal fun SearchField(
    query: String, hint: String, enabled: Boolean, update: (String) -> Unit, search: (String) -> Unit,
) {
    val focus = androidx.compose.ui.platform.LocalFocusManager.current
    OutlinedTextField(
        value = query, onValueChange = update, modifier = Modifier.fillMaxWidth(), singleLine = true,
        shape = RoundedCornerShape(20.dp), placeholder = { Text(hint, style = small) },
        keyboardActions = KeyboardActions(onSearch = { if (enabled) { search(query.trim()); focus.clearFocus() } }),
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
        colors = OutlinedTextFieldDefaults.colors(unfocusedBorderColor = ink.border),
        leadingIcon = { ToolButton(Icons.Outlined.Search, hint, enabled = enabled) { search(query.trim()); focus.clearFocus() } },
        trailingIcon = { if (query.isNotEmpty()) ToolButton(Icons.Outlined.Close, s("Clear search"), enabled = enabled) {
            update("")
            search("")
        } },
    )
}
