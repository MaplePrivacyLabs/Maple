package cloud.opensecret.maple.work

import android.content.Context
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.maple_work_mobile.*

internal val LocalWork = staticCompositionLocalOf<WorkClient> { error("Missing Work client") }
internal val LocalPreferences = staticCompositionLocalOf { Preferences() }

// UniFFI wakes continuations on its Rust worker. An unconfined dispatcher
// (including Compose tests) could poll the next Rust future recursively
// inside JNA's native callback. Also keep decoding large replies off Main.
internal suspend fun <T> onWorker(block: suspend () -> T): T =
    withContext(Dispatchers.Default) { block() }

internal data class Preferences(
    val appearance: String = "system",
    val language: String = "system",
    val summaries: Boolean = true,
    val voice: String? = null,
    val speed: Float = 1f,
)

internal data class Outgoing(
    val ticket: ULong,
    val sessionScope: ULong,
    val host: String?,
    val task: String,
    val editor: ULong,
    val previousUser: String?,
    val text: String,
    val files: List<DraftFile>,
) {
    fun pending(state: WorkState): Boolean = state.stage == Stage.CONVERSATION &&
        state.sessionScope == sessionScope && (state.phone != null) == (host == null) &&
        state.selected?.endpoint == host && state.chat?.id == task && state.chat?.editor == editor &&
        (state.busy || state.ticket == ticket) && !state.unresolved && !state.resuming

    companion object {
        fun create(state: WorkState, rows: List<TranscriptRow>, text: String): Outgoing? {
            val host = state.selected?.endpoint
            if (host == null && state.phone == null) return null
            val chat = state.chat ?: return null
            if (!chat.canSend || state.unresolved || chat.history != null || chat.run != null ||
                (host != null && text.trimStart().startsWith('/'))) return null
            val short = if (text.length > 2048) text.take(2048).trimEnd { it.isHighSurrogate() } + "…" else text
            return Outgoing(state.ticket, state.sessionScope, host, chat.id, chat.editor,
                rows.lastOrNull { it.kind == RowKind.USER }?.id, short, chat.attachments)
        }
    }
}

/** The UI may skip frames, but the receiver applies every splice in order.
 * A bad splice requests Rust's full reset before accepting any more input. */
internal data class Screen(
    val sequence: ULong = 0u,
    val state: WorkState? = null,
    val rows: List<TranscriptRow> = emptyList(),
    val entries: List<TurnEntry> = emptyList(),
    val preview: ULong = 0u,
    val outgoing: Outgoing? = null,
    val stopped: Boolean = false,
) {
    fun applying(frame: WorkFrame): Screen {
        val next = frame.state ?: state ?: return Screen()
        val edit = frame.rows
        val updated = when {
            edit == null -> rows
            edit.reset -> edit.insert
            else -> {
                val first = edit.start.toInt()
                val end = first + edit.remove.toInt()
                if (first !in 0..rows.size || end !in first..rows.size) return Screen()
                buildList(rows.size + edit.insert.size - (end - first)) {
                    addAll(rows.subList(0, first))
                    addAll(edit.insert)
                    addAll(rows.subList(end, rows.size))
                }
            }
        }
        val sameTarget = state?.sessionScope == next.sessionScope &&
            state.selected?.endpoint == next.selected?.endpoint && state.chat?.id == next.chat?.id
        val reader = when (next.panel) {
            is Panel.Preview -> if (sameTarget && state?.panel is Panel.Preview) preview else frame.sequence
            is Panel.FullOutput -> if (sameTarget && state?.panel is Panel.FullOutput) preview else frame.sequence
            else -> 0uL
        }
        val layout = if (edit == null) entries else
            TurnEntry.update(entries, updated, if (edit.reset) 0 else edit.start.toInt())
        return Screen(frame.sequence, next, updated, layout, reader, outgoing?.takeIf { it.pending(next) })
    }
}

/** One account actor per process. Activities and rotations only subscribe. */
internal class WorkClient(private val app: WorkApplication) {
    private val prefs = app.getSharedPreferences("appearance", Context.MODE_PRIVATE)
    private val settings = MutableStateFlow(Preferences(
        appearance = prefs.getString("appearance", null) ?: "system",
        language = prefs.getString("language", null) ?: "system",
        summaries = prefs.getBoolean("summaries", true),
        voice = prefs.getString("voice", null),
        speed = prefs.getFloat("speed", 1f),
    ))
    val preferences = settings.asStateFlow()
    private val mutable = MutableStateFlow(Screen())
    val frames = mutable.asStateFlow()
    private var active = false
    private var core: WorkCore? = null
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    val previews = Previews(app, scope, frames)
    val imports = FileImports(app, this, scope)
    val exports = PhoneExports(app, this, scope)
    private var composing: Pair<ULong, TextFieldValue>? = null

    init {
        scope.launch {
            frames.map { it.state?.chat?.editor }.distinctUntilChanged().collect { editor ->
                if (composing?.first != editor) composing = null
            }
        }
        scope.launch {
            try {
                val client = app.connect() ?: return@launch
                core = client
                client.setSummaryGeneration(settings.value.summaries)
                client.foreground(active)
                onWorker {
                    while (true) {
                        val frame = client.nextFrame(mutable.value.sequence) ?: break
                        mutable.update { it.applying(frame) }
                    }
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                // Never log credentials, paths, account details or host errors.
            } catch (_: LinkageError) {
                // An incompatible/missing library is a configuration failure.
            } finally {
                core?.shutdown()
                core?.close()
                core = null
                mutable.value = Screen(stopped = true)
            }
        }
    }

    fun preferences(change: Preferences.() -> Preferences) {
        val next = settings.value.change()
        prefs.edit().putString("appearance", next.appearance).putString("language", next.language)
            .putBoolean("summaries", next.summaries).putString("voice", next.voice)
            .putFloat("speed", next.speed).apply()
        if (next.summaries != settings.value.summaries) core?.setSummaryGeneration(next.summaries)
        settings.value = next
    }

    fun dispatch(view: WorkState, action: Intent): Boolean {
        if (!active || view.resuming || core?.dispatch(view.ticket, action) != true) return false
        if (action is Intent.Submit && action.delivery == Delivery.Send) {
            mutable.update { now ->
                val preview = Outgoing.create(view, now.rows, action.text)
                if (preview != null && now.state?.let(preview::pending) == true) {
                    now.copy(outgoing = preview)
                } else now
            }
        }
        return true
    }

    // Rust consumes edits without echoing a whole frame per keystroke.
    // Keep just this editor across Activity recreation. Never put a
    // private message in savedInstanceState or restore stale IME spans.
    fun input(chat: Chat): TextFieldValue =
        composing?.takeIf { it.first == chat.editor }?.second?.copy(composition = null)
            ?: TextFieldValue(chat.draft, TextRange(chat.draft.length))

    fun edit(editor: ULong, value: TextFieldValue) {
        if (!active || frames.value.state?.chat?.editor != editor) return
        val prior = composing
        composing = editor to value
        if (prior?.first != editor || prior.second.text != value.text) core?.editDraft(editor, value.text)
    }

    fun memoryPressure() {
        core?.memoryPressure()
    }

    fun foreground(on: Boolean) {
        active = on
        if (!on) mutable.update { it.copy(outgoing = null) }
        core?.foreground(on)
    }
}
