package cloud.opensecret.maple.work

import android.system.Os
import androidx.compose.ui.autofill.ContentType
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.lifecycle.Lifecycle
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.UUID
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import uniffi.maple_work_mobile.*

/** The only live path is opt-in, compiled in the Local test APK only.
 * Inputs are written to an app-private FIFO. No credentials in build
 * settings, launch arguments, screenshots or test result messages. */
class LocalControllerTest {
    @get:Rule val rule = createAndroidComposeRule<MainActivity>()
    private val app get() = rule.activity.application as WorkApplication
    private val work get() = app.work

    @Test fun deviceOnlyRecordsAreAtomicAndBoundToTheirSlot() {
        val vault = DeviceVault(app)
        val slot = "test/${UUID.randomUUID()}"
        try {
            assertEquals(VaultRead.Missing, vault.read(slot))
            assertEquals(VaultResult.FAILED, vault.change(slot, VaultChange.UPDATE, byteArrayOf(1)))
            assertEquals(VaultResult.DONE, vault.change(slot, VaultChange.ADD, byteArrayOf(2, 3)))
            assertEquals(VaultResult.FAILED, vault.change(slot, VaultChange.ADD, byteArrayOf(5)))
            assertArrayEquals(byteArrayOf(2, 3), (DeviceVault(app).read(slot) as VaultRead.Present).value)
            assertEquals(VaultResult.DONE, vault.change(slot, VaultChange.UPDATE, byteArrayOf(4)))
            assertArrayEquals(byteArrayOf(4), (vault.read(slot) as VaultRead.Present).value)
        } finally {
            assertEquals(VaultResult.DONE, vault.change(slot, VaultChange.DELETE, byteArrayOf()))
        }
        assertEquals(VaultRead.Missing, vault.read(slot))
    }

    private fun privateInput(name: String): String {
        val file = File(app.cacheDir, "work-smoke-$name")
        if (file.exists()) check(file.delete())
        Os.mkfifo(file.absolutePath, 384) // 0600
        try {
            return file.bufferedReader().use { it.readLine() }.also { check(it.length in 1..4096) }
        } finally {
            file.delete()
        }
    }

    private fun awaitStage(vararg stages: Stage, after: ULong? = null): WorkState {
        rule.waitUntil(60_000) {
            val current = work.frames.value.state
            current != null && current.ticket != after && !current.busy &&
                (current.stage in stages || current.issue != null)
        }
        val state = requireNotNull(work.frames.value.state)
        check(state.stage in stages) { "Unexpected stage ${state.stage}, issue ${state.issue?.message()}" }
        return state
    }

    @Test fun localRegistrationValidationAndLogin() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("workLocal") == "register")
        check(app.packageName == "cloud.opensecret.maple.agent.native_local")
        awaitStage(Stage.SIGNED_OUT)
        fun credential(tag: String, type: ContentType) {
            rule.onNodeWithTag(tag).assert(SemanticsMatcher.expectValue(SemanticsProperties.ContentType, type))
        }
        credential("email", signInEmail)
        credential("password", ContentType.Password)
        rule.onNodeWithTag("switch-auth").performClick()
        credential("email", registrationEmail)
        credential("password", ContentType.NewPassword)
        credential("confirmation", ContentType.NewPassword)
        rule.onNodeWithTag("oauth-google").assertDoesNotExist()
        rule.onNodeWithTag("oauth-apple").assertDoesNotExist()
        rule.onNodeWithTag("oauth-github").assertDoesNotExist()
        // Throwaway identity for this Local server only.
        val email = "mobile-${UUID.randomUUID()}@example.invalid"
        val password = UUID.randomUUID().toString()
        rule.onNodeWithTag("email").performTextInput(email)
        rule.onNodeWithTag("password").performTextInput(password)
        rule.onNodeWithTag("confirmation").performTextInput("different")
        rule.onNodeWithTag("register").performScrollTo().performClick()
        rule.waitUntil(5_000) { work.frames.value.state?.issue == Issue.PasswordMismatch }
        rule.onNodeWithTag("password").performTextInput(password)
        rule.onNodeWithTag("confirmation").performTextInput(password)
        rule.onNodeWithTag("register").performScrollTo().performClick()
        val first = awaitStage(Stage.CONVERSATION)
        check(first.phone != null && first.account?.email == email && first.account?.services != null)
        rule.runOnIdle { check(work.dispatch(first, Intent.SignOut)) }
        awaitStage(Stage.SIGNED_OUT, after = first.ticket)
        rule.onNodeWithTag("email").performTextInput(email)
        rule.onNodeWithTag("password").performTextInput(password)
        rule.onNodeWithTag("sign-in").performScrollTo().performClick()
        val restored = awaitStage(Stage.CONVERSATION)
        check(restored.phone != null && restored.account?.email == email && restored.account?.services != null)
        rule.runOnIdle { check(work.dispatch(restored, Intent.SignOut)) }
        awaitStage(Stage.SIGNED_OUT, after = restored.ticket)
    }

    private fun signInOnThisPhone(): WorkState {
        val email = privateInput("email")
        val password = privateInput("password")
        rule.onNodeWithTag("email").performTextInput(email)
        rule.onNodeWithTag("password").performTextInput(password)
        rule.onNodeWithTag("sign-in").performScrollTo().performClick()
        return awaitStage(Stage.CONVERSATION).also {
            check(it.phone != null && it.selected == null)
        }
    }

    @Test fun chatWithoutAComputer() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("workLocal") == "phone")
        check(app.packageName == "cloud.opensecret.maple.agent.native_local")
        val start = awaitStage(Stage.SIGNED_OUT, Stage.CONVERSATION)
        val fresh = if (start.stage == Stage.SIGNED_OUT) signInOnThisPhone() else start
        val page = requireNotNull(fresh.chat)
        // One opt-in inference on a fresh local account. Never submit
        // into a task, an existing conversation or a saved draft.
        check(fresh.phone != null && fresh.selected == null && fresh.list.rows.isEmpty())
        check(page.draft.isEmpty() && page.run == null && work.frames.value.rows.isEmpty())
        rule.waitUntil(30_000) { work.frames.value.state?.chat?.canSend == true }
        rule.onNodeWithTag("phone-menu").assertIsDisplayed()
        rule.onNodeWithTag("task-details").assertDoesNotExist()
        val field = rule.onNodeWithTag("composer")
        field.performTextInput("Name one planet in our solar system. Just its name.")
        rule.onNodeWithTag("send").assertIsEnabled().performClick()
        rule.waitUntil(90_000) {
            val frame = work.frames.value
            frame.state?.chat?.canSend == true && frame.rows.any { it.kind == RowKind.ASSISTANT && it.text.isNotBlank() }
        }
        val reply = requireNotNull(work.frames.value.state)
        check(reply.phone?.notice == null && reply.list.rows.single().id == page.id)
        val marker = "Keep this follow-up"
        field.performTextReplacement(marker)
        val client = work
        rule.activityRule.scenario.moveToState(Lifecycle.State.CREATED)
        rule.waitUntil(10_000) { client.frames.value.state?.resuming == true }
        val preview = requireNotNull(client.frames.value.state)
        check(preview.ticket == 0uL && preview.chat?.id == page.id && preview.account?.services == null)
        rule.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
        rule.waitUntil(30_000) { client.frames.value.state?.let { it.ticket != 0uL && !it.resuming && !it.busy } == true }
        field.assertTextContains(marker)
        rule.onNodeWithContentDescription("Back").performClick()
        check(awaitStage(Stage.PROJECTS).phone != null)
        rule.onNodeWithTag("this-phone").performClick()
        rule.onNodeWithTag("open-phone-chat").assertDoesNotExist()
        rule.onNodeWithTag("new-phone-chat").performClick()
        val next = awaitStage(Stage.CONVERSATION)
        check(next.chat?.id != page.id && next.chat?.draft == "" && next.phone != null)
        rule.waitUntil(20_000) { client.frames.value.state?.chat?.model == reply.chat?.model }
        rule.onNodeWithContentDescription("Back").performClick()
        awaitStage(Stage.PROJECTS)
        rule.onNodeWithTag("open-phone-chat").performClick()
        val reopened = awaitStage(Stage.CONVERSATION)
        check(reopened.phone != null && reopened.chat?.id == page.id)
        field.assertTextContains(marker)
        check(client.frames.value.rows.count { it.kind == RowKind.USER } == 1)
    }

    @Test fun phoneHistoryBelongsToTheAccountButDraftsEndAtSignOut() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("workLocal") == "accounts")
        check(app.packageName == "cloud.opensecret.maple.agent.native_local")
        // Only the disposable fixture prepared by chatWithoutAComputer.
        val first = awaitStage(Stage.CONVERSATION)
        val id = first.list.rows.single().id
        check(first.phone != null && first.chat?.id == id && first.chat?.draft == "Keep this follow-up")
        check(first.chat?.run == null && first.computers.none { it.pairing == PairState.PAIRED })
        fun signOut(state: WorkState) {
            rule.runOnIdle { check(work.dispatch(state, Intent.SignOut)) }
            awaitStage(Stage.SIGNED_OUT, after = state.ticket)
            check(work.frames.value.rows.isEmpty())
        }
        signOut(first)
        rule.onNodeWithTag("switch-auth").performClick()
        val password = UUID.randomUUID().toString()
        rule.onNodeWithTag("email").performTextInput("mobile-${UUID.randomUUID()}@example.invalid")
        rule.onNodeWithTag("password").performTextInput(password)
        rule.onNodeWithTag("confirmation").performTextInput(password)
        rule.onNodeWithTag("register").performScrollTo().performClick()
        val other = awaitStage(Stage.CONVERSATION)
        check(other.phone != null && other.sessionScope != first.sessionScope)
        check(other.list.rows.isEmpty() && other.chat?.draft == "" && work.frames.value.rows.isEmpty())
        signOut(other)
        val original = signInOnThisPhone()
        check(original.list.rows.single().id == id && original.chat?.draft == "")
        rule.onNodeWithContentDescription("Back").performClick()
        awaitStage(Stage.PROJECTS)
        rule.onNodeWithTag("open-phone-chat").performClick()
        val reopened = awaitStage(Stage.CONVERSATION)
        check(reopened.chat?.id == id && reopened.chat?.draft == "")
        check(work.frames.value.rows.count { it.kind == RowKind.USER } == 1)
        check(work.frames.value.rows.any { it.kind == RowKind.ASSISTANT && it.text.isNotBlank() })
    }

    @Test fun signInPairAndReadTheDesktopTask() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("workLocal") == "live")
        check(app.packageName == "cloud.opensecret.maple.agent.native_local")
        val target = InstrumentationRegistry.getArguments().getString("workComputer") ?: "Maple Work Mac"
        val loggedOut = awaitStage(Stage.SIGNED_OUT, Stage.COMPUTERS, Stage.CONVERSATION, Stage.PROJECTS)
        val initial = if (loggedOut.stage == Stage.SIGNED_OUT) signInOnThisPhone() else loggedOut
        if (initial.stage != Stage.COMPUTERS) {
            rule.runOnIdle { check(work.dispatch(initial, Intent.Computers)) }
        }
        val directory = awaitStage(Stage.COMPUTERS)
        val host = directory.computers.single { it.name == target }
        check(host.listed)
        if (host.pairing == PairState.NEW) {
            rule.onNode(hasText(target) and hasClickAction()).performClick()
            val code = privateInput("pair")
            rule.onNodeWithTag("pairing-code").performTextInput(code.lowercase())
            rule.onAllNodesWithText("Pair").onLast().performClick()
        } else rule.onNode(hasText(target) and hasClickAction()).performClick()
        val projects = awaitStage(Stage.PROJECTS)
        val task = projects.projects.flatMap { it.tasks }.single { it.title == "Add two numbers" }
        rule.onNodeWithText(task.title).performClick()
        val opened = awaitStage(Stage.CONVERSATION)
        assertEquals(task.id, opened.chat?.id)
        assertTrue(work.frames.value.rows.any { it.kind == RowKind.ASSISTANT })
        val prior = requireNotNull(opened.chat).draft
        val marker = prior + " Rotation check"
        val field = rule.onNodeWithTag("composer")
        field.performTextReplacement(marker)
        // Rotate before the 650 ms persistence timer, without asking
        // the Rust actor to publish a frame to echo the user's input.
        rule.activityRule.scenario.recreate()
        rule.waitForIdle()
        check(field.fetchSemanticsNode().config[androidx.compose.ui.semantics.SemanticsProperties.EditableText].text == marker)
        val client = work
        repeat(3) {
            rule.activityRule.scenario.moveToState(Lifecycle.State.CREATED)
            rule.waitUntil(10_000) { client.frames.value.state?.resuming == true }
            val preview = requireNotNull(client.frames.value.state)
            check(preview.ticket == 0uL && preview.chat?.id == task.id)
            assertNull(preview.account?.services)
            assertTrue(client.frames.value.rows.any { it.kind == RowKind.ASSISTANT })
            rule.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
            val resumed = awaitStage(Stage.CONVERSATION)
            assertEquals(opened.sessionScope, resumed.sessionScope)
            check(resumed.selected?.endpoint == host.endpoint && resumed.chat?.id == task.id)
            check(resumed.chat?.draft == marker)
            assertEquals(opened.chat?.draftScope, resumed.chat?.draftScope)
            assertFalse(resumed.resuming)
        }
        field.performTextReplacement(prior)
        rule.activityRule.scenario.moveToState(Lifecycle.State.CREATED)
        rule.waitUntil(10_000) { client.frames.value.state?.resuming == true }
        check(client.frames.value.state?.chat?.draft == prior)
        rule.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
        awaitStage(Stage.CONVERSATION)
    }
}
