package cloud.opensecret.maple.work

import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.lifecycle.lifecycleScope
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import uniffi.maple_work_mobile.*

/** A synthetic, opt-in Local recording. No microphone or user content. */
class SpeechTest {
    @get:Rule val rule = createAndroidComposeRule<MainActivity>()

    @Test fun transcribeFixtureAndPlayThroughThePhone() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("workLocal") == "voice")
        val app = rule.activity.application as WorkApplication
        check(app.packageName == "cloud.opensecret.maple.agent.native_local")
        val file = File(app.cacheDir, "work-test-comet.wav")
        check(file.isFile && file.length() in 8_044..1_000_000)
        val wav = try { file.readBytes() } finally { file.delete() }
        rule.waitUntil(60_000) {
            val frame = app.work.frames.value.state
            frame?.account?.services != null && !frame.busy && !frame.resuming
        }
        val service = requireNotNull(app.work.frames.value.state?.account?.services)
        val reply = try {
            runBlocking { withTimeout(60_000) { onWorker { service.transcribe(wav) } } }
        } finally {
            wav.fill(0)
        }
        check(reply is VoiceReply.Transcript) { "Voice result: ${reply.javaClass.simpleName}" }
        check(listOf("purple", "sky", "snow").all { reply.text.contains(it, ignoreCase = true) })

        val voice = rule.runOnIdle {
            Voice(app, rule.activity.lifecycleScope, service).also {
                it.speak("test", Preferences()) { "A bright purple comet moves across the sky." }
            }
        }
        try {
            rule.waitUntil(60_000) { voice.phase != VoicePhase.LOADING }
            rule.runOnIdle {
                check(voice.phase == VoicePhase.PLAYING && voice.problem == null)
                voice.toggle()
                check(voice.phase == VoicePhase.PAUSED)
                voice.toggle()
                check(voice.phase == VoicePhase.PLAYING)
            }
            rule.waitUntil(30_000) { voice.phase == VoicePhase.IDLE }
            check(voice.row == null && voice.problem == null)
        } finally {
            rule.runOnIdle { voice.stop() }
        }
    }
}
