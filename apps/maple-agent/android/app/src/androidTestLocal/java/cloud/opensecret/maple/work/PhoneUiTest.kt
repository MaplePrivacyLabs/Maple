package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.material3.Surface
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import uniffi.maple_work_mobile.*

/** Synthetic frames on the real Compose surface. No Work Activity, credentials
 * or network. A task deliberately shares its ID with a phone chat. */
class PhoneUiTest {
    @get:Rule val rule = createComposeRule()
    private val remote = conversation()
    private val local = remote.copy(
        selected = null, phone = PhoneState(emptyList(), false, null),
        chat = remote.chat!!.copy(title = "", project = "", settingsRevision = null),
    )
    private fun summary(id: String, title: String = id) = TaskSummary(
        id = id, title = title, draft = false, model = null, working = false, waiting = false,
        settled = false, archived = false, pinned = false, reopen = null, project = "", updatedMs = 0,
    )

    private fun display(
        scale: Float = 1f, language: () -> String = { "system" }, content: @Composable () -> Unit,
    ) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext.applicationContext as WorkApplication
        rule.setContent {
            WorkTheme(Preferences(language = language())) {
                CompositionLocalProvider(
                    LocalWork provides app.work, LocalDensity provides Density(LocalDensity.current.density, scale),
                ) {
                    Surface(Modifier.fillMaxHeight().widthIn(max = 360.dp)) { content() }
                }
            }
        }
    }

    @Test fun directJoinStaysOnHomeAndReturnsThereWithoutTheBrowser() {
        val direct = remote.copy(workspace = remote.workspace.copy(direct = true))
        val joining = direct.copy(chat = null, busy = true, stage = Stage.CONNECTING)
        assertEquals(Place.Home, joining.place)
        assertEquals(Place.Home, joining.copy(stage = Stage.PROJECTS).place)
        assertEquals(Intent.Workspaces, direct.place.back)
        assertEquals(Intent.Projects, remote.place.back)
        assertEquals(Intent.Projects, local.place.back)
        assertNotEquals(local.place, direct.place)
        assertNotEquals(remote.place, remote.copy(selected = remote.selected!!.copy(endpoint = "laptop")).place)
        assertEquals(Intent.Workspaces, joining.copy(stage = Stage.DISCONNECTED, busy = false).place.back)
        val all = local.copy(chat = null, stage = Stage.PROJECTS, phone = PhoneState(emptyList(), true, null))
        assertEquals(Place.Library, all.place)
        assertEquals(Intent.Workspaces, all.place.back)
    }

    @Test fun phonePreviewNeverMovesToAComputerOrNewEditor() {
        val outgoing = requireNotNull(Outgoing.create(local, emptyList(), "/a literal slash"))
        assertTrue(outgoing.pending(local))
        assertFalse(outgoing.pending(remote))
        assertFalse(outgoing.pending(local.copy(sessionScope = local.sessionScope + 1u)))
        assertFalse(outgoing.pending(local.copy(phone = null)))
        assertFalse(outgoing.pending(local.copy(chat = local.chat!!.copy(editor = 42u))))
        assertFalse(outgoing.pending(local.copy(resuming = true)))
        assertNull(Outgoing.create(remote, emptyList(), "/help"))
    }

    @Test fun localAttachmentMenuOffersPhotosAndFilesWithoutComputerCommands() {
        display(language = { "en" }) { Workspace(Screen(state = local), local) }
        rule.onNodeWithTag("phone-add-file").performClick()
        for (title in listOf("Choose Files", "Photo Library", "Paste image")) {
            rule.onNodeWithText(title).assertIsDisplayed()
        }
        rule.onNodeWithText("Skills and commands").assertDoesNotExist()
        rule.onNodeWithText("Ask a side question").assertDoesNotExist()
    }

    @Test fun localizedComposersKeepTheirActivityResultOwner() {
        // Start with a saved language, then switch with a live composer.
        // Both Dictate and the remote attachment picker register launchers.
        var language by mutableStateOf("de")
        var screen by mutableStateOf(local)
        var settings by mutableStateOf(false)
        display(language = { language }) {
            Workspace(Screen(state = screen), screen)
            if (settings) Settings(screen) { settings = false }
        }
        rule.onNodeWithText("Dieses Gerät").assertIsDisplayed()
        rule.runOnIdle { settings = true }
        rule.onNodeWithText("Einstellungen").assertIsDisplayed()
        rule.runOnIdle { language = "es" }
        rule.onNodeWithText("Configuración").assertIsDisplayed()
        rule.runOnIdle { settings = false }
        rule.onNodeWithText("Este teléfono").assertIsDisplayed()
        rule.runOnIdle { screen = remote }
        rule.onNodeWithTag("add-file").assertIsDisplayed()
        rule.runOnIdle { language = "ko" }
        rule.onNodeWithTag("add-file").assertIsDisplayed()
        rule.runOnIdle { screen = local }
        rule.onNodeWithText("이 휴대전화").assertIsDisplayed()
    }

    @Test fun theComposerOnlyShowsNewCopiesAndTheMenuKeepsBothKinds() {
        val input = PhoneDocument("a", "Ledger.xlsx", "f12345678.xlsx", 12uL, false, 1u, true)
        val saved = input.copy(pending = false)
        val draft = PhoneDocument("b", "Review.docx", "f87654321.docx", 11uL, true, 1u, false)
        val archived = local.copy(phone = PhoneState(listOf(saved, draft), false, null))
        var current by mutableStateOf(local.copy(phone = PhoneState(listOf(input), false, null)))
        display { Workspace(Screen(state = current), current) }
        rule.onNodeWithTag("phone-file").assertIsDisplayed()
        rule.runOnIdle { current = archived }
        rule.onNodeWithTag("phone-file").assertDoesNotExist()
        rule.onNodeWithTag("phone-draft").assertDoesNotExist()
        rule.onNodeWithTag("phone-menu").performClick()
        rule.onNodeWithTag("phone-file-menu").assertIsDisplayed()
    }

    @Test fun onlyStandaloneFilenamesFromThisChatGetLargeTapTargets() {
        val file = PhoneDocument("a", "Review.docx", "f87654321.docx", 11uL, true, 1u, false)
        val state = local.copy(phone = PhoneState(listOf(file), false, null))
        fun link(text: String, id: String) = RichSpan(text, false, false, false, false, "maple-file://chat/$id", 0u)
        fun line(span: RichSpan) = RichBlock(BlockStyle.Paragraph, 0u, null, false, listOf(span))
        val row = message("files").copy(blocks = listOf(
            line(link(file.name, file.id)), line(link("Open the memo", file.id)), line(link("Old.docx", "gone"))
        ))
        display { RichReply(row, listOf(row), state) }
        rule.onNodeWithTag("open-file").assertHasClickAction().assertIsDisplayed()
        rule.onNodeWithText("Open the memo").assertIsDisplayed()
        rule.onNodeWithText("Old.docx").assertIsDisplayed()
    }

    @Test fun conversationFilesDistinguishDraftsAndOriginals() {
        val docs = listOf(
            PhoneDocument("a", "Ledger.xlsx", "f12345678.xlsx", 12uL, false, 1u, false),
            PhoneDocument("b", "Review.docx", "f87654321.docx", 11uL, true, 1u, false),
        )
        val state = local.copy(phone = PhoneState(docs, false, null))
        display { PhoneFileList(state, state.chat!!) }
        rule.onNodeWithTag("phone-draft").assertIsDisplayed()
        rule.onNodeWithTag("phone-copy").assertIsDisplayed()
        rule.onNodeWithContentDescription("Ledger.xlsx").assertIsDisplayed()
        rule.onNodeWithContentDescription("Review.docx").assertIsDisplayed()
    }

    @Test fun freshPhoneChatDoesNotExposeDesktopActionsWhileLoading() {
        val screen = local.copy(chat = local.chat!!.copy(model = null, canSend = false, canChooseModel = false))
        display { Workspace(Screen(state = screen), screen) }
        rule.onNodeWithTag("phone-menu").assertIsDisplayed()
        rule.onNodeWithTag("composer").assertIsDisplayed()
        rule.onNodeWithText("Loading models…").assertIsDisplayed()
        rule.onNodeWithTag("task-details").assertDoesNotExist()
        rule.onNodeWithText("Read only").assertDoesNotExist()
        rule.onNodeWithTag("send").assertIsNotEnabled()
        rule.onNodeWithTag("composer").performTextInput("Wait for the catalog")
        rule.onNodeWithTag("send").assertIsNotEnabled()
    }

    @Test fun foldedWorkspaceStillExposesComputerAndPhoneReviews() {
        val peer = remote.selected!!
        val pending = ActivityItem(12u, peer.endpoint, "one", "Approval", ActivityKind.PERMISSION, true)
        val project = WorkspaceProject("/local", "Orbit", listOf(WorkspaceTask("one", "Plot orbit", true)))
        val host = WorkspaceHost(peer.endpoint, 7u, listOf(project), listOf("unlisted"))
        val state = local.copy(
            stage = Stage.PROJECTS, chat = null, activity = listOf(pending),
            list = local.list.copy(rows = listOf(summary("one", "Look up Mars").copy(waiting = true))),
            workspace = WorkspaceState(listOf(host), false, false, emptyList()),
        )
        display { Workspace(Screen(state = state), state) }
        rule.onNodeWithText("Plot orbit").assertIsDisplayed()
        rule.onNodeWithText("Resume draft").assertIsDisplayed()
        rule.onAllNodesWithText("Review").assertCountEquals(2)
        rule.onNodeWithTag("workspace-project").performClick()
        rule.onNodeWithText("Plot orbit").assertDoesNotExist()
        rule.onNodeWithTag("workspace-review").assertIsDisplayed().assertHasClickAction()
        rule.onNodeWithTag("workspace-computer").performClick()
        rule.onNodeWithText("Resume draft").assertDoesNotExist()
        rule.onNodeWithTag("this-phone").performClick()
        rule.onNodeWithText("Look up Mars").assertDoesNotExist()
        rule.onNodeWithTag("new-phone-chat").assertIsEnabled()
        rule.onAllNodesWithTag("workspace-review").assertCountEquals(2)
    }

    @Test fun joiningAComputerKeepsTheSamePhoneRowsAndNoComputerTitleLeaksIntoThem() {
        val history = listOf("four", "three", "two", "one").map { summary(it) }
        val home = local.copy(stage = Stage.PROJECTS, chat = null, list = local.list.copy(rows = history))
        var state by mutableStateOf(home)
        display { Workspace(Screen(state = state), state) }
        rule.onNodeWithTag("all-phone-chats").assertIsEnabled()
        rule.runOnIdle {
            state = remote.copy(stage = Stage.CONNECTING, busy = true, chat = null,
                workspace = remote.workspace.copy(direct = true),
                list = remote.list.copy(rows = listOf(summary("computer-only").copy(waiting = true))))
        }
        rule.onNodeWithTag("all-phone-chats").assertIsDisplayed().assertIsNotEnabled()
        rule.onNodeWithText("four").assertIsDisplayed()
        rule.onNodeWithText("computer-only").assertDoesNotExist()
        rule.onNodeWithTag("workspace-review").assertDoesNotExist()
        rule.runOnIdle { state = home }
        rule.onNodeWithTag("all-phone-chats").assertIsEnabled()
    }

    @Test fun oldResultRemainsInReachAndDoesNotHighlightAnUnrelatedRemoteTask() {
        val rows = listOf("four", "three", "two", "one").map { summary(it) }
        val place = Place.PhoneChat("one", true)
        assertEquals(listOf("four", "three", "one"), rows.recentChats(place).map { it.id })
        assertEquals(rows.take(3), rows.recentChats(remote.place))
        val state = local.copy(stage = Stage.PROJECTS, chat = null,
            phone = PhoneState(emptyList(), true, null), list = local.list.copy(rows = rows))
        display { Workspace(Screen(state = state), state) }
        rule.onNode(hasSetTextAction()).performTextInput("OnE")
        rule.onNodeWithText("one").assertIsDisplayed()
        rule.onNodeWithText("two").assertDoesNotExist()
        rule.onNode(hasSetTextAction()).performTextReplacement("missing")
        rule.onNodeWithText("No matching chats").assertIsDisplayed()
        rule.onNodeWithContentDescription("Clear search").performClick()
        rule.onNodeWithText("two").assertIsDisplayed()
    }

    @Test fun savingAndResumingAreDifferentActionsAtLargeFontSizes() {
        var notice by mutableStateOf(PhoneNotice.INTERRUPTED)
        display(2f) {
            val state = local.copy(phone = PhoneState(emptyList(), false, notice))
            PhoneStatus(state, state.chat)
        }
        rule.onNodeWithTag("continue-phone").assertIsEnabled().assertIsDisplayed()
        rule.runOnIdle { notice = PhoneNotice.UNSAVED }
        rule.onNodeWithTag("continue-phone").assertDoesNotExist()
        rule.onNodeWithTag("retry-phone").assertIsEnabled().assertIsDisplayed()
        rule.runOnIdle { notice = PhoneNotice.LIMIT }
        rule.onNodeWithTag("retry-phone").assertDoesNotExist()
        rule.onNodeWithTag("continue-phone").assertDoesNotExist()
    }
}
