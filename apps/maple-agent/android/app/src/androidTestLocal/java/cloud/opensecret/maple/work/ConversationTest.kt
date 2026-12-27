package cloud.opensecret.maple.work

import android.net.Uri
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayInputStream
import java.io.File
import java.util.Locale
import kotlin.random.Random
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test
import uniffi.maple_work_mobile.*

internal fun message(text: String, kind: RowKind = RowKind.ASSISTANT, id: String = text) =
    TranscriptRow(id, 0u, false, kind, null, false, text, null, null, null, false, emptyList())

internal fun conversation(): WorkState {
    val task = Chat(
        id = "one", project = "Samples", rowsEpoch = 1L, title = "Experiment", model = "Model", nextModel = null,
        run = null, mode = Access.READ_ONLY, settingsRevision = 2u, canSend = true, canChooseModel = true,
        earlier = false, history = null, editing = null, queueRevision = 0u, queued = emptyList(),
        review = null, editor = 8u, draftScope = 8u, draft = "", attachments = emptyList(),
        agents = null, aside = null, compacting = false,
    )
    val peer = Peer("desktop", "Computer", "12345678", PairState.PAIRED, true)
    return WorkState(
        workspace = WorkspaceState(emptyList(), false, false, emptyList()), phone = null,
        ticket = 1u, sessionScope = 3u, stage = Stage.CONVERSATION, devRelay = false, busy = false,
        resuming = false, account = null, computers = listOf(peer), connected = listOf(peer.endpoint),
        matches = null, activity = emptyList(), selected = peer, retrying = false, projects = emptyList(),
        moreProjects = false, list = TaskList(Shelf.Projects, emptyList(), false, 0u, false, 0u, false),
        preferencesUnsaved = false, chat = task, panel = null, issue = null, notice = null, unresolved = false,
    )
}

class ConversationTest {
    @Test fun recentRemoteUpdatesNeverReadAsScheduledInTheFuture() {
        val tick = 1_800_000_000_000L
        val en = TaskAge(Locale.ENGLISH)
        val de = TaskAge(Locale.GERMAN)
        for (delta in listOf(-59_999L, 0L, 15_000L, 120_000L)) {
            assertEquals("now", en.format(tick + delta, tick))
        }
        for (minutes in listOf(0, 1, 60, 1440)) {
            val updated = tick - 60_000L * minutes
            if (minutes > 0) assertNotEquals("now", en.format(updated, tick))
            assertNotEquals(en.format(updated, tick), de.format(updated, tick))
        }
        val week = tick - 604_800_000L
        assertEquals(dateLabel(week / 1000, Locale.ENGLISH), en.format(week, tick))
    }

    @Test fun aSpliceThatCutsOrJoinsAGroupMatchesAFullRelayout() {
        val random = Random(118)
        var next = 0
        fun rows() = List(random.nextInt(9)) {
            val kind = when (random.nextInt(5)) {
                0 -> RowKind.USER
                1 -> RowKind.ASSISTANT
                2 -> RowKind.THINKING
                else -> RowKind.TOOL
            }
            val row = message((next++).toString(), kind)
            if (kind == RowKind.TOOL && random.nextInt(6) == 0) row.copy(status = "failed") else row
        }
        var frame = Screen(state = conversation())
        repeat(500) {
            val start = random.nextInt(frame.rows.size + 1)
            val removed = random.nextInt(frame.rows.size - start + 1)
            val added = rows()
            val expected = frame.rows.take(start) + added + frame.rows.drop(start + removed)
            frame = frame.applying(WorkFrame(frame.sequence + 1u, null,
                RowPatch(false, start.toUInt(), removed.toUInt(), added)))
            assertEquals(expected, frame.rows)
            assertEquals(TurnEntry.update(emptyList(), expected, 0), frame.entries)
        }
        val invalid = frame.applying(WorkFrame(800u, null, RowPatch(false, UInt.MAX_VALUE, 1u, emptyList())))
        assertNull(invalid.state)
        assertEquals(0uL, invalid.sequence)
        val file = FileReference("sample", "image.png", 5u, "image/png")
        assertFalse(message("output", RowKind.TOOL).copy(files = listOf(file)).foldable)
    }

    @Test fun aFailedToolKeepsItsPlaceThroughRetryAndCompletion() {
        val tool = message("first", RowKind.TOOL, "first")
        val rows = listOf(message("plan", RowKind.THINKING, "plan"), tool.copy(status = "running"))
        val live = TurnEntry.update(emptyList(), rows, 0)
        val recovered = listOf(rows.first(), tool.copy(status = "failed"),
            message("retry", RowKind.TOOL, "retry").copy(status = "completed"),
            message("answer", RowKind.ASSISTANT, "answer"))
        val entries = TurnEntry.update(live, recovered, 1)
        assertEquals(listOf(live.single().copy(end = 3)), entries.filter { it.steps })
        assertEquals(2, entries.size)
        for (status in listOf("waiting", "pending", "denied", "cancelled", "unknown")) {
            assertFalse(tool.copy(status = status).foldable)
        }
    }

    @Test fun optimisticMessageIsReplacedByItsOwnTurnAndNeverReplayed() {
        val view = conversation()
        val task = requireNotNull(view.chat)
        val before = message("Repeat", RowKind.USER, "first")
        val rows = listOf(before)
        val sent = requireNotNull(Outgoing.create(view, rows, "Repeat"))
        val frame = Screen(state = view, rows = rows, outgoing = sent)
        assertEquals(Phase.SENDING, frame.phase(task))
        val echoed = frame.applying(WorkFrame(2u, view.copy(busy = true),
            RowPatch(false, 1u, 0u, listOf(before.copy(id = "second")))))
        assertEquals(Phase.WORKING, echoed.phase(task))
        assertNull(echoed.applying(WorkFrame(3u, view.copy(ticket = 2u), null)).outgoing)
        assertFalse(sent.pending(view.copy(unresolved = true)))
        assertFalse(sent.pending(view.copy(resuming = true)))
        assertFalse(sent.pending(view.copy(chat = task.copy(editor = 9u))))
        assertFalse(sent.pending(view.copy(selected = view.selected?.copy(endpoint = "another"))))
        assertNull(Outgoing.create(view, rows, " /btw why?"))
        assertNull(Outgoing.create(view.copy(chat = task.copy(run = "busy")), rows, "later"))
    }

    @Test fun copyIncludesEveryPieceOfOneFenceWithOriginalLineEndings() {
        val style = BlockStyle.Code("python", 0u)
        fun piece(body: String, start: ULong, id: String = "reply"): TranscriptRow {
            val span = RichSpan(body, false, false, false, false, null, 0u)
            val block = RichBlock(style.copy(start = start), 0u, null, false, listOf(span))
            return message(body, id = id).copy(blocks = listOf(block))
        }
        val first = piece("if True:\r\n    print(", 0u)
        val other = piece("unrelated", 0u, "other")
        val pieces = listOf(first, piece("42)\n", 0u), piece("another fence", 30u), other)
        assertEquals("if True:\r\n    print(42)\n", pieces.codeText(first, style))
    }

    @Test fun typedAnswersRespectEachCardsMultiplicity() {
        val selected = Response().pick("A", true).pick("B", true)
        assertEquals(listOf("A", "B"), selected.write("A", true).answers())
        assertEquals(listOf("B", "custom"), selected.pick("A", true).write("custom", true).answers())
        assertEquals(listOf("custom"), selected.write("custom", false).answers())
        assertEquals(listOf("only"), selected.write("custom", true).pick("only", false).answers())
        assertTrue(Response().write("   ", false).answers().isEmpty())
    }

    @Test fun externalLinksAndFileImportsHaveSeparateAdmissionRules() = runBlocking {
        assertEquals("example.net", externalLink("https://example.net/path")?.host)
        listOf("file:///documents", "intent://maple", "https://someone@example.net/",
            "data:text/plain,test", "https://example.net/\u202Etxt", "//example.net").forEach {
            assertNull(externalLink(it))
        }
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = privateDirectory(context.cacheDir)
        try {
            val target = File(directory, "example")
            val bytes = ByteArray(65538) { 4 }
            copySelection(ByteArrayInputStream(bytes), target, bytes.size)
            assertArrayEquals(bytes, target.readBytes())
            assertTrue(runCatching { copySelection(ByteArrayInputStream(bytes), target, bytes.size - 1) }.isFailure)
            assertTrue(target.length() < bytes.size)
            assertTrue(runCatching { pickedFile(context, Uri.fromFile(target), false, directory) }.isFailure)
        } finally { directory.deleteRecursively() }
        Unit
    }

    @Test fun audioSourceHonorsRandomReadsAndWipesItsBufferOnClose() {
        val bytes = byteArrayOf(1, 2, 3, 4)
        val out = ByteArray(8)
        SpokenAudio(bytes).use { audio ->
            assertEquals(4L, audio.size)
            assertEquals(2, audio.readAt(2, out, 1, 6))
            assertArrayEquals(byteArrayOf(0, 3, 4, 0, 0, 0, 0, 0), out)
            assertEquals(-1, audio.readAt(4, out, 0, 1))
            assertEquals(-1, audio.readAt(Long.MAX_VALUE, out, 0, 1))
            assertEquals(0, audio.readAt(0, out, 0, 0))
        }
        assertArrayEquals(ByteArray(4), bytes)
    }
}
