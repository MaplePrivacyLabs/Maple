package cloud.opensecret.maple.work

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.*
import kotlinx.coroutines.*
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean

private const val sampleRate = 16_000
private const val perSecond = sampleRate * 2
private const val header = 44

/** Single-channel little-endian PCM. Plaintext microphone audio stays in
 * memory. Only an explicit Transcribe hands a WAV to the account service. */
internal class Dictation {
    private val finished = AtomicBoolean()
    private val buffers = mutableListOf<ByteArray>()
    private var used = 0

    fun finish() = finished.set(true)

    // All access except finish() is serialized on the recording job.
    suspend fun capture(context: Context, time: (Int) -> Unit) = withContext(Dispatchers.IO) {
        check(context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED)
        val channel = AudioFormat.CHANNEL_IN_MONO
        val format = AudioFormat.ENCODING_PCM_16BIT
        val min = AudioRecord.getMinBufferSize(sampleRate, channel, format)
        check(min > 0)
        val mic = AudioRecord(MediaRecorder.AudioSource.MIC, sampleRate, channel, format, maxOf(min, perSecond / 2))
        try {
            check(mic.state == AudioRecord.STATE_INITIALIZED)
            mic.startRecording()
            check(mic.recordingState == AudioRecord.RECORDSTATE_RECORDING)
            while (!finished.get() && used < 600 * perSecond) {
                ensureActive()
                val offset = used % perSecond
                if (used / perSecond == buffers.size) buffers.add(ByteArray(perSecond))
                val read = mic.read(buffers.last(), offset, minOf(perSecond - offset, perSecond / 10), AudioRecord.READ_NON_BLOCKING)
                check(read >= 0)
                if (read == 0) delay(25)
                else {
                    used += read
                    if (used % perSecond == 0) withContext(Dispatchers.Main) { time(used / perSecond) }
                }
            }
        } finally {
            mic.release()
        }
    }

    fun wav(): ByteArray? {
        if (used < perSecond / 4) return null
        return ByteBuffer.allocate(header + used).order(ByteOrder.LITTLE_ENDIAN).apply {
            put("RIFF".toByteArray()).putInt(used + 36).put("WAVEfmt ".toByteArray()).putInt(16)
            putShort(1).putShort(1).putInt(sampleRate).putInt(perSecond).putShort(2).putShort(16)
            put("data".toByteArray()).putInt(used)
            for (buffer in buffers) put(buffer, 0, minOf(remaining(), buffer.size))
        }.array()
    }

    fun clear() {
        buffers.forEach { it.fill(0) }
        buffers.clear()
        used = 0
    }
}

internal class SpokenAudio(private val bytes: ByteArray) : MediaDataSource() {
    override fun getSize(): Long = bytes.size.toLong()

    override fun readAt(position: Long, buffer: ByteArray, offset: Int, size: Int): Int {
        if (size == 0) return 0
        if (position < 0 || position >= bytes.size) return -1
        val from = position.toInt()
        val count = minOf(size, bytes.size - from)
        bytes.copyInto(buffer, offset, from, from + count)
        return count
    }

    override fun close() { bytes.fill(0) }
}

internal class Reader(context: Context, interrupted: (Boolean) -> Unit) {
    private val audio = requireNotNull(context.getSystemService(AudioManager::class.java))
    private val attributes = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()
    private var focus: AudioFocusRequest? = null
    private var player: MediaPlayer? = null
    private val listener = AudioManager.OnAudioFocusChangeListener {
        if (focus != null && it < 0) interrupted(it == AudioManager.AUDIOFOCUS_LOSS)
    }

    private fun acquire() {
        if (focus != null) return
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
            .setOnAudioFocusChangeListener(listener)
            .setWillPauseWhenDucked(true)
            .setAudioAttributes(attributes).build()
        check(audio.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        focus = request
    }

    private fun abandon() {
        val request = focus ?: return
        focus = null
        audio.abandonAudioFocusRequest(request)
    }

    suspend fun play(bytes: ByteArray, started: () -> Unit) {
        SpokenAudio(bytes).use { source ->
            val clip = MediaPlayer()
            player = clip
            try {
                val prepared = CompletableDeferred<Boolean>()
                val ended = CompletableDeferred<Boolean>()
                clip.setAudioAttributes(attributes)
                clip.setOnPreparedListener { prepared.complete(true) }
                clip.setOnCompletionListener { ended.complete(true) }
                clip.setOnErrorListener { _, _, _ ->
                    prepared.complete(false)
                    ended.complete(false)
                    true
                }
                clip.setDataSource(source)
                clip.prepareAsync()
                check(prepared.await())
                acquire()
                clip.start()
                started()
                check(ended.await())
            } finally {
                if (player === clip) {
                    player = null
                    clip.release()
                }
            }
        }
    }

    fun pause() {
        player?.pause()
        abandon()
    }

    fun resume() {
        acquire()
        checkNotNull(player).start()
    }

    fun release() {
        player?.release()
        player = null
        abandon()
    }
}
