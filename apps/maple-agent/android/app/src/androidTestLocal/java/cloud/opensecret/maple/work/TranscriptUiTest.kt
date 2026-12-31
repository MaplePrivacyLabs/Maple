package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.material3.Surface
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Rule
import org.junit.Test
import uniffi.maple_work_mobile.*

/** Real Compose layout, synthetic frames. The host activity isn't a Work
 * activity and never activates the account actor or submits an intent. */
class TranscriptUiTest {
    @get:Rule val rule = createComposeRule()
    private val client get() =
        (InstrumentationRegistry.getInstrumentation().targetContext.applicationContext as WorkApplication).work
    private val state = conversation()
    private val chat = requireNotNull(state.chat)

    private fun display(content: @Composable () -> Unit) {
        rule.setContent {
            WorkTheme(Preferences()) {
                CompositionLocalProvider(LocalWork provides client) {
                    Surface(Modifier.fillMaxSize()) { content() }
                }
            }
        }
    }

    @Test fun signInAndRegistrationKeepEveryProviderReadableAtLargeTextSizes() {
        val signedOut = state.copy(stage = Stage.SIGNED_OUT, devRelay = true, chat = null)
        display {
            val density = Density(LocalDensity.current.density, fontScale = 2f)
            CompositionLocalProvider(LocalDensity provides density) {
                Box(Modifier.requiredWidth(320.dp)) { SignIn(signedOut, remember { LoginBrowser() }) }
            }
        }
        fun verifyProviders() {
            for (name in listOf("Apple", "Google", "GitHub")) {
                val layouts = mutableListOf<TextLayoutResult>()
                rule.onNodeWithText(name).performScrollTo().assertIsDisplayed().assertIsEnabled()
                    .performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
                val label = layouts.single()
                val button = rule.onNodeWithTag("oauth-${name.lowercase()}").fetchSemanticsNode().boundsInRoot
                check(label.lineCount == 1 && !label.didOverflowHeight && !label.isLineEllipsized(0) &&
                    label.multiParagraph.maxIntrinsicWidth <= label.size.width + 1 && button.width > label.size.width) {
                    "$name lines=${label.lineCount}, size=${label.size}, textWidth=${label.multiParagraph.maxIntrinsicWidth}, " +
                        "width=${label.multiParagraph.width}, button=${button.width}"
                }
            }
        }
        verifyProviders()
        rule.onNodeWithTag("switch-auth").performScrollTo().performClick()
        rule.onNodeWithTag("confirmation").performScrollTo().assertIsDisplayed()
        rule.onNodeWithTag("register").performScrollTo().assertIsEnabled()
        verifyProviders()
    }

    @Test fun doneUsesTheCurrentPanelEvenWhenTheBusyFrameWasSkipped() {
        var active by mutableStateOf("Task details")
        var closed: String? = null
        display {
            val panel = active
            PanelPage(panel, busy = false, close = { closed = panel }) {}
        }
        rule.onNodeWithText("Task details").assertIsDisplayed()
        rule.runOnIdle { active = "Commands" }
        rule.onNodeWithText("Commands").assertIsDisplayed()
        rule.onNodeWithTag("panel-done").assertIsEnabled().performClick()
        rule.runOnIdle { check(closed == "Commands") }
    }

    @Test fun reconnectingUsesTheTaskSubtitleWithoutMovingTheConversation() {
        var visible by mutableStateOf(state)
        display {
            val frame = remember(visible) {
                Screen().applying(WorkFrame(1u, visible, RowPatch(true, 0u, 0u, listOf(message("Saved reply")))))
            }
            Workspace(frame, visible)
        }
        val header = rule.onNodeWithTag("task-details")
        val reply = rule.onNodeWithText("Saved reply")
        header.assertIsEnabled().assert(hasText("Experiment") and hasText("Computer"))
        val position = reply.assertIsDisplayed().fetchSemanticsNode().boundsInRoot
        rule.runOnIdle { visible = state.copy(ticket = 0u, resuming = true, busy = true) }
        rule.mainClock.advanceTimeBy(650)
        header.assertIsNotEnabled().assert(hasText("Experiment") and hasText("Reconnecting…"))
        check(reply.fetchSemanticsNode().boundsInRoot == position)
        rule.runOnIdle { visible = state }
        header.assertIsEnabled().assert(hasText("Experiment") and hasText("Computer"))
        rule.onNodeWithText("Reconnecting…").assertDoesNotExist()
        check(reply.fetchSemanticsNode().boundsInRoot == position)
    }

    @Test fun aReaderCanFollowOrInspectDuringContinuedStreaming() {
        val live = chat.copy(run = "running")
        val view = state.copy(chat = live)
        var frame by mutableStateOf(Screen().applying(WorkFrame(1u, view, RowPatch(true, 0u, 0u,
            List(800) { message("Reply " + it) }))))
        display {
            val voice = rememberVoice(view, live)
            Transcript(frame, view, live, voice, Modifier.fillMaxSize())
        }
        fun append(start: Int) = rule.runOnIdle {
            repeat(50) { offset ->
                val patch = RowPatch(false, frame.rows.size.toUInt(), 0u, listOf(message("Reply " + (start + offset))))
                frame = frame.applying(WorkFrame(frame.sequence + 1u, null, patch))
            }
        }
        rule.onNodeWithText("Reply 799").assertIsDisplayed()
        append(800)
        rule.onNodeWithText("Reply 849").assertIsDisplayed()
        rule.onNodeWithTag("transcript").performScrollToIndex(651)
        rule.onNodeWithText("Reply 199").assertIsDisplayed()
        append(850)
        rule.onNodeWithText("Reply 199").assertIsDisplayed()
        rule.onNodeWithTag("latest").performClick()
        rule.onNodeWithText("Reply 899").assertIsDisplayed()
        rule.onNodeWithTag("latest").assertDoesNotExist()
    }

    @Test fun codeWrapsInsideThePhoneWithoutChangingItsText() {
        val body = "blend = lambda a, b: tuple(round((x + y) / 2) for x, y in zip(a, b))"
        val content = RichSpan(body, false, false, false, false, null, 0u)
        val code = RichBlock(BlockStyle.Code("python", 0u), 0u, null, false, listOf(content))
        val row = message(body).copy(blocks = listOf(code))
        display {
            Box(Modifier.width(230.dp)) { RichReply(row, listOf(row)) }
        }
        val results = mutableListOf<TextLayoutResult>()
        rule.onNodeWithText(body).performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(results) }
        val layout = results.single()
        check(layout.lineCount > 1 && !layout.hasVisualOverflow && layout.layoutInput.text.text == body)
    }

    @Test fun largeTracesStayFoldedButAFailedToolIsVisible() {
        val steps = List(600) { message("step " + it, RowKind.TOOL).copy(summary = "Read file " + it) }
        val error = message("raw tool output", RowKind.TOOL).copy(summary = "Rejected", status = "failed")
        val frame = Screen().applying(WorkFrame(1u, state, RowPatch(true, 0u, 0u, steps + error)))
        display {
            val voice = rememberVoice(state, chat)
            Transcript(frame, state, chat, voice, Modifier.fillMaxSize())
        }
        rule.onNodeWithText("Rejected").assertIsDisplayed()
        rule.onNodeWithText("Read file 0").assertDoesNotExist()
        rule.onNodeWithTag("turn-steps").performClick()
        rule.onNodeWithText("Read file 0").assertIsDisplayed()
        rule.onNodeWithTag("turn-steps").performClick()
        rule.onNodeWithText("Rejected").assertIsDisplayed()
    }

    @Test fun aTruncatedApprovalCanOnlyBeDenied() {
        val prompt = Approval("write", "File", "changesProject", Access.AUTO, null, false, null)
        val review = Review("one", ReviewKind.Permission(prompt))
        display { ReviewPage(state, chat, review) {} }
        rule.onNodeWithTag("request").performScrollToNode(hasTestTag("deny"))
        rule.onNodeWithTag("deny").assertIsEnabled()
        rule.onNodeWithTag("allow-once").assertDoesNotExist()
    }

    @Test fun choosingFullAccessRequiresConfirmation() {
        display {
            Box(Modifier.padding(16.dp)) { TaskMode(state, chat) }
        }
        rule.onNodeWithTag("task-mode").performClick()
        rule.onNodeWithText("Full access").performClick()
        rule.onNodeWithText("Use full access?").assertIsDisplayed()
        rule.onNodeWithText("Cancel").performClick()
        rule.onNodeWithText("Read only").assertIsDisplayed()
    }

    @Test fun aQuestionCanBeSkippedOrAnsweredWithCustomText() {
        val card = QuestionCard("Choice", "Which one?", false, listOf(AnswerOption("One", "First item")))
        val review = Review("one", ReviewKind.Questions(listOf(card)))
        display { ReviewPage(state, chat, review) {} }
        val list = rule.onNodeWithTag("request")
        list.performScrollToNode(hasTestTag("submit-answer"))
        rule.onNodeWithTag("submit-answer").assertIsNotEnabled()
        list.performScrollToNode(hasTestTag("skip-question"))
        rule.onNodeWithTag("skip-question").assertIsEnabled()
        list.performScrollToNode(hasTestTag("custom-answer"))
        rule.onNodeWithTag("custom-answer").performTextInput("other")
        list.performScrollToNode(hasTestTag("submit-answer"))
        rule.onNodeWithTag("submit-answer").assertIsEnabled()
    }
}
