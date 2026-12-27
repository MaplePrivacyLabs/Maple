package cloud.opensecret.maple.work

import android.app.Service
import android.content.Intent
import android.os.Bundle
import android.os.IBinder
import android.os.SharedMemory
import com.google.android.gms.tasks.Tasks
import com.google.mlkit.common.MlKit
import com.google.mlkit.vision.common.InputImage
import com.google.mlkit.vision.text.TextRecognition
import com.google.mlkit.vision.text.TextRecognizer
import com.google.mlkit.vision.text.latin.TextRecognizerOptions
import java.util.concurrent.TimeUnit
import kotlin.math.roundToInt

/** Only this process loads the bundled recognizer. The isolated renderer
 * keeps the PDF and the app owns chat state. No user text enters logs. */
class TextService : Service() {
    private companion object {
        private var recognizer: TextRecognizer? = null
    }

    @Synchronized
    private fun reader(): TextRecognizer {
        recognizer?.let { return it }
        MlKit.initialize(applicationContext)
        return TextRecognition.getClient(TextRecognizerOptions.DEFAULT_OPTIONS).also { recognizer = it }
    }

    override fun onBind(intent: Intent): IBinder = object : ITextReader.Stub() {
        @Synchronized
        override fun recognize(pixels: SharedMemory, width: Int, height: Int): Bundle? =
            pixels.use {
                try {
                    val bitmap = pageBitmap(it, width, height)
                    val task = reader().process(InputImage.fromBitmap(bitmap, 0))
                    // The recognizer can still be reading after a timeout.
                    task.addOnCompleteListener { bitmap.recycle() }
                    val result = Tasks.await(task, 10, TimeUnit.SECONDS)
                    val text = ArrayList<String>()
                    val positions = ArrayList<Float>()
                    var chars = 0
                    val lines = result.textBlocks.flatMap { it.lines }
                    // A PDF can rotate the entire page. ML Kit reads vertical
                    // glyphs, but its bounding boxes remain in the bitmap's
                    // axes. Rotate the coordinates back before grouping rows.
                    val weights = IntArray(4)
                    for (line in lines) {
                        val quarter = ((line.angle / 90f).roundToInt() + 4) % 4
                        weights[quarter] += line.text.length
                    }
                    val rotation = weights.indices.firstOrNull { weights[it] > weights.sum() / 2 } ?: 0
                    for (line in lines) {
                        val box = line.boundingBox ?: return null
                        chars += line.text.length
                        if (text.size >= 4096 || chars > 48 * 1024) return null
                        text.add(line.text)
                        when (rotation) {
                            1 -> positions.addAll(listOf(box.top.toFloat(), -box.exactCenterX(), box.width().toFloat()))
                            2 -> positions.addAll(listOf(-box.right.toFloat(), -box.exactCenterY(), box.height().toFloat()))
                            3 -> positions.addAll(listOf(-box.bottom.toFloat(), box.exactCenterX(), box.width().toFloat()))
                            else -> positions.addAll(listOf(box.left.toFloat(), box.exactCenterY(), box.height().toFloat()))
                        }
                    }
                    Bundle().apply {
                        putStringArrayList("lines", text)
                        putFloatArray("positions", positions.toFloatArray())
                    }
                } catch (_: Exception) { null }
            }
    }
}
