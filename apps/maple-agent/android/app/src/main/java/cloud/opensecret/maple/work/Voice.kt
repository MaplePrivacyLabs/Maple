package cloud.opensecret.maple.work

import android.Manifest
import android.content.*
import android.media.AudioManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import kotlinx.coroutines.*
import uniffi.maple_work_mobile.*

private fun VoiceReply.problem(): String = when (this) {
    VoiceReply.Plan -> "Voice isn’t available on this plan."
    VoiceReply.RateLimited -> "Too many voice requests. Try again later."
    VoiceReply.Empty -> "No speech detected. Try recording again."
    VoiceReply.Invalid -> "Maple couldn’t process this audio. Try again."
    else -> "Couldn’t reach Maple for voice. Try again."
}

internal enum class VoicePhase {
    IDLE, REQUESTING, RECORDING, RECORDED, TRANSCRIBING, LOADING, PLAYING, PAUSED
}

@Stable
internal class Voice(
    private val context: Context,
    private val scope: CoroutineScope,
    private val services: AccountServices?,
) {
    var phase by mutableStateOf(VoicePhase.IDLE)
        private set
    var seconds by mutableIntStateOf(0)
        private set
    var problem by mutableStateOf<String?>(null)
        private set
    var row by mutableStateOf<String?>(null)
        private set

    val dictating get() = phase in VoicePhase.REQUESTING..VoicePhase.TRANSCRIBING
    private var operation: Job? = null
    private var recording: Dictation? = null
    private var done: CompletableDeferred<(String) -> Unit>? = null
    private val reader = Reader(context) { permanent ->
        if (!permanent && phase == VoicePhase.PLAYING) toggle() else stop()
    }

    fun stop() {
        operation?.cancel()
        if (operation != null) services?.cancelVoice()
        operation = null
        recording?.finish()
        recording = null
        done = null
        reader.release()
        seconds = 0
        row = null
        phase = VoicePhase.IDLE
        problem = null
    }

    private fun fail(message: String) {
        stop()
        problem = message
    }

    fun request(launch: () -> Unit) {
        if (services == null || dictating) return
        stop()
        phase = VoicePhase.REQUESTING
        launch()
    }

    fun record(granted: Boolean) {
        val client = services ?: return
        if (phase != VoicePhase.REQUESTING) return
        if (!granted) return fail("Allow microphone access in Settings to dictate a message.")
        val capture = Dictation()
        val result = CompletableDeferred<(String) -> Unit>()
        recording = capture
        done = result
        phase = VoicePhase.RECORDING
        operation = scope.launch {
            try {
                capture.capture(context) { seconds = it }
                if (!result.isCompleted) phase = VoicePhase.RECORDED
                val insert = result.await()
                val wav = capture.wav() ?: return@launch fail("Record a longer clip and try again.")
                capture.clear()
                val response = try {
                    onWorker { client.transcribe(wav) }
                } finally {
                    wav.fill(0)
                }
                ensureActive()
                if (response is VoiceReply.Transcript) {
                    stop()
                    insert(response.text)
                } else fail(response.problem())
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                ensureActive()
                fail(if (phase == VoicePhase.TRANSCRIBING) "Couldn’t reach Maple for voice. Try again."
                    else "Couldn’t start recording.")
            } finally {
                capture.clear()
            }
        }
    }

    fun transcribe(insert: (String) -> Unit) {
        if (phase == VoicePhase.RECORDING || phase == VoicePhase.RECORDED) {
            phase = VoicePhase.TRANSCRIBING
            recording?.finish()
            done?.complete(insert)
        }
    }

    fun speak(id: String, preferences: Preferences, text: () -> String) {
        val client = services ?: return
        if (dictating) return
        stop()
        row = id
        phase = VoicePhase.LOADING
        operation = scope.launch {
            try {
                val parts = onWorker { spokenChunks(text()) }
                if (parts.isEmpty()) return@launch fail("There’s no text to read aloud.")
                val options = speechOptions()
                val voice = options.voices.find { it.id == preferences.voice }?.id ?: options.defaultVoice
                val speed = preferences.speed.takeIf { it in options.speeds } ?: options.defaultSpeed
                fun fetch(i: Int) = async(Dispatchers.Default) { client.speak(parts[i], voice, speed) }
                var next = fetch(0)
                for (index in parts.indices) {
                    phase = VoicePhase.LOADING
                    val clip = next.await()
                    ensureActive()
                    if (clip !is VoiceReply.Clip) return@launch fail(clip.problem())
                    reader.play(clip.bytes) {
                        phase = VoicePhase.PLAYING
                        if (index < parts.lastIndex) next = fetch(index + 1)
                    }
                }
                stop()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                ensureActive()
                fail("Couldn’t play this response.")
            }
        }
    }

    fun toggle() {
        try {
            when (phase) {
                VoicePhase.PLAYING -> { reader.pause(); phase = VoicePhase.PAUSED }
                VoicePhase.PAUSED -> { reader.resume(); phase = VoicePhase.PLAYING }
                else -> Unit
            }
        } catch (_: Exception) {
            fail("Couldn’t resume playback.")
        }
    }
}

@Composable
internal fun rememberVoice(state: WorkState, chat: Chat): Voice {
    val context = LocalContext.current.applicationContext
    val scope = rememberCoroutineScope()
    val service = state.account?.services
    val voice = remember(state.sessionScope, state.selected?.endpoint, chat.id, service != null, state.resuming) {
        Voice(context, scope, service)
    }
    // Home followed by an immediate return (or another window taking
    // focus) can skip ON_STOP. The permission prompt itself also pauses
    // us, so keep only the unfulfilled request until it answers.
    LifecycleEventEffect(Lifecycle.Event.ON_PAUSE) {
        if (voice.phase != VoicePhase.REQUESTING) voice.stop()
    }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { voice.stop() }
    DisposableEffect(voice, chat.editor) {
        onDispose { if (voice.dictating) voice.stop() }
    }
    DisposableEffect(voice) {
        val disconnected = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: android.content.Intent) { voice.stop() }
        }
        ContextCompat.registerReceiver(context, disconnected, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY),
            ContextCompat.RECEIVER_NOT_EXPORTED)
        onDispose {
            voice.stop()
            context.unregisterReceiver(disconnected)
        }
    }
    return voice
}

@Composable
internal fun Dictate(voice: Voice, enabled: Boolean) {
    val mic = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { voice.record(it) }
    if (LocalCatalog.current?.transcription == true && !voice.dictating) {
        ToolButton(Icons.Outlined.MicNone, s("Dictate"), Modifier.testTag("dictate"), enabled) {
            voice.request { mic.launch(Manifest.permission.RECORD_AUDIO) }
        }
    }
}

@Composable
internal fun VoiceBar(voice: Voice) {
    if (voice.dictating || (voice.phase == VoicePhase.IDLE && voice.problem == null)) return
    Surface(color = ink.sidebar, shape = RoundedCornerShape(16.dp)) {
        Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            val problem = voice.problem
            if (problem != null) {
                Text(s(problem), Modifier.weight(1f).testTag("voice-error"), style = small)
                ToolButton(Icons.Outlined.Close, s("Dismiss"), action = voice::stop)
            } else {
                if (voice.phase == VoicePhase.LOADING) {
                    CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    Caption(s("Preparing audio…"), Modifier.weight(1f).padding(start = 6.dp))
                } else {
                    val paused = voice.phase == VoicePhase.PAUSED
                    ToolButton(if (paused) Icons.Outlined.PlayArrow else Icons.Outlined.Pause,
                        s(if (paused) "Resume" else "Pause"), Modifier.testTag("voice-play-pause"), action = voice::toggle)
                    Spacer(Modifier.weight(1f))
                }
                TextButton(voice::stop, Modifier.testTag("stop-reading")) { Text(s("Stop reading")) }
            }
        }
    }
}

@Composable
internal fun DictationBar(voice: Voice, insert: (String) -> Unit) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        if (voice.phase == VoicePhase.RECORDING || voice.phase == VoicePhase.RECORDED) {
            Icon(Icons.Outlined.GraphicEq, null, tint = ink.accent)
            if (voice.phase == VoicePhase.RECORDING) {
                Text("%d:%02d".format(workLocale, voice.seconds / 60, voice.seconds % 60),
                    Modifier.weight(1f).testTag("recording-time"), fontFamily = Mono)
            } else Caption(s("Recording stopped"), Modifier.weight(1f))
            TextButton({ voice.transcribe(insert) }, Modifier.testTag("finish-dictation")) { Text(s("Transcribe")) }
        } else {
            CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
            Caption(s(if (voice.phase == VoicePhase.TRANSCRIBING) "Transcribing…" else "Preparing microphone…"),
                Modifier.weight(1f).padding(start = 8.dp))
        }
        ToolButton(Icons.Outlined.Close, s("Cancel"), Modifier.testTag("cancel-dictation"), action = voice::stop)
    }
}
