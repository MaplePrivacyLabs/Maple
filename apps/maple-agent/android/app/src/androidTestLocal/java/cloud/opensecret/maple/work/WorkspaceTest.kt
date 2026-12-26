package cloud.opensecret.maple.work

import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import uniffi.maple_work_mobile.*

/** Read-only tour using previously paired, isolated Local profiles.
 * Never run account mutations, trust changes, installs or sign-outs. */
class WorkspaceTest {
    @get:Rule val rule = createAndroidComposeRule<MainActivity>()
    private val work get() = (rule.activity.application as WorkApplication).work

    private fun awaitState(predicate: (WorkState) -> Boolean): WorkState {
        rule.waitUntil(30_000) {
            work.frames.value.state?.let { !it.busy && !it.resuming && predicate(it) } == true
        }
        rule.waitForIdle()
        return requireNotNull(work.frames.value.state)
    }

    private fun see(text: String) = rule.waitUntil(20_000) {
        rule.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()
    }

    private fun tap(text: String) {
        see(text)
        rule.onAllNodesWithText(text).onFirst().performClick()
        rule.waitForIdle()
    }

    private fun checkPage(page: String, element: String) {
        rule.onNodeWithText(page).performScrollTo().performClick()
        see(element)
        rule.onNode(hasContentDescription("Back") and hasAnyAncestor(isDialog())).performClick()
        see("Settings")
        rule.waitForIdle()
    }

    private fun closePanel() {
        rule.onNodeWithTag("panel-done").assertIsEnabled().performClick()
        awaitState { it.panel == null }
    }

    @Test fun phoneAndTwoComputersKeepIndependentDrafts() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("workLocal") == "workspaces")
        check(rule.activity.packageName == "cloud.opensecret.maple.agent.native_local")
        val first = awaitState { it.stage == Stage.PROJECTS || it.stage == Stage.CONVERSATION || it.stage == Stage.COMPUTERS }
        rule.runOnIdle { check(work.dispatch(first, Intent.Workspaces)) }
        fun home() = awaitState { it.place == Place.Home && it.workspace.hosts.size == 2 &&
            it.workspace.hosts.all { host -> host.projects.any { p -> p.tasks.any { t -> t.title == "Add two numbers" } } } }
        val list = home()
        val hosts = list.computers.filter { it.endpoint in list.connected }
        check(hosts.map { it.name }.toSet() == setOf("Maple Work Mac", "Maple Work Studio"))
        val task = "Add two numbers"
        fun back() {
            rule.onNodeWithContentDescription("Back").performClick()
            home()
        }
        fun draft(expected: String, next: String) {
            val field = rule.onNodeWithTag("composer")
            check(field.fetchSemanticsNode().config[androidx.compose.ui.semantics.SemanticsProperties.EditableText].text == expected)
            field.performTextReplacement(next)
            rule.waitForIdle()
        }
        fun open(host: Peer, expected: String, next: String) {
            rule.onNodeWithTag("workspaces").performScrollToNode(hasText(task))
            tap(task)
            val state = awaitState { it.place is Place.Task }
            check(state.phone == null && state.workspace.direct && state.selected?.endpoint == host.endpoint)
            check(state.chat?.run == null && state.chat?.review == null)
            draft(expected, next)
            back()
        }
        fun swap(previous: Peer, next: Peer) {
            for (host in listOf(previous, next)) {
                rule.onNodeWithTag("workspaces").performScrollToNode(hasText(host.name))
                tap(host.name)
            }
        }
        fun phone(expected: String, next: String) {
            rule.onNodeWithTag("workspaces").performScrollToIndex(0)
            rule.onNodeWithTag("new-phone-chat").performClick()
            val state = awaitState { it.place is Place.PhoneChat }
            check(state.selected == null && work.frames.value.rows.isEmpty())
            draft(expected, next)
            back()
        }
        // Dedicated Local profiles with empty drafts. No message is sent.
        phone("", "Phone idea")
        open(hosts[0], "", "First computer")
        swap(hosts[0], hosts[1])
        open(hosts[1], "", "Second computer")
        phone("Phone idea", "")
        open(hosts[1], "Second computer", "")
        swap(hosts[1], hosts[0])
        open(hosts[0], "First computer", "")
    }

    @Test fun computerTaskAndAccountPages() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("workLocal") == "panels")
        check(rule.activity.packageName == "cloud.opensecret.maple.agent.native_local")
        val start = awaitState { it.stage in listOf(Stage.PROJECTS, Stage.COMPUTERS, Stage.CONVERSATION) }
        if (start.stage != Stage.COMPUTERS) rule.runOnIdle { check(work.dispatch(start, Intent.Computers)) }
        val directory = awaitState { it.stage == Stage.COMPUTERS }
        check(directory.connected.size >= 2)
        rule.onNodeWithContentDescription("Settings").performClick()
        see("Account")
        checkPage("Account", "Sign-in method")
        checkPage("Signed-in devices", "Active sessions")
        checkPage("Usage and billing", "Uncached input tokens")
        checkPage("Voice", "Reading voice")
        rule.onNode(hasContentDescription("Back") and hasAnyAncestor(isDialog())).performClick()
        val target = directory.computers.first { it.name == "Maple Work Studio" }
        rule.onNode(hasText(target.name) and hasClickAction()).performClick()
        awaitState { it.stage == Stage.PROJECTS && it.selected?.endpoint == target.endpoint }

        rule.onNodeWithContentDescription("Computer options").performClick()
        tap("Computer updates")
        awaitState { it.panel is Panel.Maintenance }
        see("Reported status")
        closePanel()
        rule.onNodeWithContentDescription("Computer options").performClick()
        tap("Tools and integrations")
        awaitState { it.panel is Panel.Features }
        see("Integrations")
        closePanel()
        rule.onNodeWithContentDescription("Add project").performClick()
        tap("Browse folders")
        awaitState { it.panel is Panel.Folders }
        see("Use this folder")
        closePanel()

        tap("Add two numbers")
        awaitState { it.stage == Stage.CONVERSATION }
        rule.onNodeWithTag("task-details").performClick()
        awaitState { it.panel is Panel.Details }
        see("Task integrations")
        rule.onNodeWithText("Skills and commands").performScrollTo().performClick()
        awaitState { it.panel is Panel.Commands }
        see("Ask a side question")
        closePanel()
    }
}
