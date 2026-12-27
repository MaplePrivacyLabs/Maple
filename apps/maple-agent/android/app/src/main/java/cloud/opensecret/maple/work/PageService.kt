package cloud.opensecret.maple.work

import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.ColorSpace
import android.graphics.ImageDecoder
import android.graphics.pdf.PdfRenderer
import android.os.IBinder
import android.os.Build
import android.system.OsConstants
import kotlin.math.roundToInt
import android.os.ParcelFileDescriptor
import android.os.SharedMemory
import java.io.File
import java.io.FileInputStream
import java.nio.channels.FileChannel
import androidx.core.graphics.createBitmap
import kotlin.math.max
import kotlinx.coroutines.*

internal const val EDGE = 2048
private const val OCR_EDGE = 1584
internal const val BYTES = 4 * EDGE * EDGE

/** Runs under an isolated UID. No app files, credentials, Rust runtime
 * or network are needed to render a remote document. */
class PageService : Service() {
    override fun onBind(intent: Intent): IBinder = object : IPageDecoder.Stub() {
        @Synchronized
        override fun decode(input: ParcelFileDescriptor, pdf: Boolean, page: Int, pixels: SharedMemory,
            scan: Boolean, text: Array<String?>): IntArray {
            return input.use { descriptor ->
                pixels.use { memory ->
                    try {
                        require(memory.size == BYTES && page >= 0)
                        if (pdf) renderPdf(descriptor, page, memory, scan, text) else renderImage(descriptor, memory)
                    } catch (_: Exception) {
                        intArrayOf()
                    }
                }
            }
        }
    }

    private fun renderPdf(input: ParcelFileDescriptor, index: Int, memory: SharedMemory, scan: Boolean,
        text: Array<String?>): IntArray =
        PdfRenderer(input).use { renderer ->
            if (scan) require(renderer.pageCount in 1..100)
            renderer.openPage(index).use { page ->
                require(page.width > 0 && page.height > 0)
                if (scan && Build.VERSION.SDK_INT >= 35) {
                    // Bound the Binder reply and keep rendering if the text layer fails.
                    text[0] = runCatching {
                        buildString {
                            for (part in page.textContents) {
                                require(part.text.length <= 48 * 1024 - length)
                                appendLine(part.text)
                            }
                        }
                    }.getOrNull()
                }
                val scale = (if (scan) OCR_EDGE else EDGE).toDouble() / max(page.width, page.height)
                val image = createBitmap((page.width * scale).roundToInt().coerceAtLeast(1),
                    (page.height * scale).roundToInt().coerceAtLeast(1), Bitmap.Config.ARGB_8888)
                try {
                    image.eraseColor(Color.WHITE)
                    page.render(image, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
                    copy(image, renderer.pageCount, memory)
                } finally { image.recycle() }
            }
        }

    private fun renderImage(input: ParcelFileDescriptor, memory: SharedMemory): IntArray =
        FileInputStream(input.fileDescriptor).use { source ->
            val length = source.channel.size()
            require(length in 1..(100L * 1024 * 1024))
            val bytes = source.channel.map(FileChannel.MapMode.READ_ONLY, 0, length)
            val image = ImageDecoder.decodeBitmap(ImageDecoder.createSource(bytes)) { decoder, info, _ ->
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                decoder.setTargetColorSpace(ColorSpace.get(ColorSpace.Named.SRGB))
                val size = info.size
                val scale = (EDGE.toDouble() / max(size.width, size.height)).coerceAtMost(1.0)
                decoder.setTargetSize((scale * size.width).toInt().coerceAtLeast(1),
                    (scale * size.height).toInt().coerceAtLeast(1))
            }
            try {
                if (image.config == Bitmap.Config.ARGB_8888) copy(image, 1, memory) else {
                    val frame = image.copy(Bitmap.Config.ARGB_8888, false)
                    try { copy(frame, 1, memory) } finally { frame.recycle() }
                }
            } finally { image.recycle() }
        }

    private fun copy(image: Bitmap, count: Int, memory: SharedMemory): IntArray {
        require(image.width in 1..EDGE && image.height in 1..EDGE && image.rowBytes == image.width * 4)
        val buffer = memory.mapReadWrite()
        try { image.copyPixelsToBuffer(buffer) } finally { SharedMemory.unmap(buffer) }
        return intArrayOf(count, image.width, image.height)
    }
}

internal data class PageImage(val pages: Int, val image: Bitmap)

internal suspend fun <T> Context.withWorker(
    service: Class<out Service>, block: suspend (IBinder) -> T?,
): T? {
    val ready = CompletableDeferred<IBinder?>()
    val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) { ready.complete(binder) }
        override fun onServiceDisconnected(name: ComponentName) { ready.complete(null) }
        override fun onBindingDied(name: ComponentName) { ready.complete(null) }
        override fun onNullBinding(name: ComponentName) { ready.complete(null) }
    }
    val app = applicationContext
    var bound = false
    return try {
        bound = app.bindService(Intent(app, service), connection, Context.BIND_AUTO_CREATE)
        if (!bound) return null
        val binder = withTimeoutOrNull(8_000) { ready.await() } ?: return null
        withContext(Dispatchers.IO) { block(binder) }
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Exception) {
        null
    } finally { if (bound) app.unbindService(connection) }
}

internal fun pageBitmap(pixels: SharedMemory, width: Int, height: Int): Bitmap {
    require(width in 1..EDGE && height in 1..EDGE && pixels.size == BYTES)
    val image = createBitmap(width, height, Bitmap.Config.ARGB_8888)
    val buffer = pixels.mapReadOnly()
    try { image.copyPixelsFromBuffer(buffer) } finally { SharedMemory.unmap(buffer) }
    return image
}

internal inline fun <T> IPageDecoder.render(
    file: ParcelFileDescriptor, pdf: Boolean, index: Int, scan: Boolean,
    consume: (SharedMemory, Int, Int, Int, String?) -> T,
): T? = SharedMemory.create("Maple page", BYTES).use { pixels ->
    val text = arrayOfNulls<String>(1)
    val result = decode(file, pdf, index, pixels, scan, text)
    if (result == null || result.size != 3) return null
    val (count, width, height) = result
    if (count <= index || width !in 1..EDGE || height !in 1..EDGE) return null
    check(pixels.setProtect(OsConstants.PROT_READ))
    consume(pixels, width, height, count, text[0])
}

internal suspend fun readPage(context: Context, file: File, pdf: Boolean, index: Int): PageImage? =
    context.withWorker(PageService::class.java) { binder ->
        ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY).use { descriptor ->
            IPageDecoder.Stub.asInterface(binder).render(descriptor, pdf, index, false) { pixels, w, h, count, _ ->
                PageImage(count, pageBitmap(pixels, w, h))
            }
        }
    }
