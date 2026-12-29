package cloud.opensecret.maple.work

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.os.*
import android.os.storage.StorageManager
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.*
import uniffi.maple_work_mobile.*

/** A read-only, seekable view of an admitted in-memory copy. PdfRenderer
 * needs random access. No backing path, provider grant or cache file. */
private val copyHandler by lazy {
    // The framework delivers onRelease after the last descriptor closes.
    // A persistent queue also covers calls from older FUSE implementations.
    Handler(HandlerThread("Maple document").apply { start() }.looper)
}

private inline fun <T> Context.withCopy(data: ByteArray, read: (ParcelFileDescriptor) -> T): T {
    val source = object : ProxyFileDescriptorCallback() {
        override fun onGetSize() = data.size.toLong()
        override fun onRead(offset: Long, size: Int, target: ByteArray): Int {
            if (offset !in 0L until data.size.toLong()) return 0
            val start = offset.toInt()
            val n = minOf(data.size - start, size, target.size)
            data.copyInto(target, 0, start, start + n)
            return n
        }
        override fun onRelease() = Unit
    }
    val manager = checkNotNull(getSystemService(StorageManager::class.java))
    return manager.openProxyFileDescriptor(ParcelFileDescriptor.MODE_READ_ONLY, source, copyHandler).use(read)
}

internal suspend fun Context.phoneImage(data: ByteArray): ByteArray? =
    withWorker(PageService::class.java) { worker ->
        withCopy(data) { copy ->
            IPageDecoder.Stub.asInterface(worker).render(copy, false, 0, false) { pixels, w, h, _, _ ->
                val image = pageBitmap(pixels, w, h)
                try {
                    // Flatten transparency on white and strip EXIF/GPS metadata.
                    if (image.hasAlpha()) {
                        Canvas(image).drawColor(Color.WHITE, android.graphics.PorterDuff.Mode.DST_OVER)
                    }
                    ByteArrayOutputStream().use { out ->
                        check(image.compress(Bitmap.CompressFormat.JPEG, 91, out))
                        out.toByteArray()
                    }
                } finally { image.recycle() }
            }
        }
    }

internal class DevicePageReader(private val app: Context) : PhonePageReader {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    override fun readPdf(data: ByteArray, first: UInt, limit: UInt, reply: ScanReply) {
        scope.launch {
            reply.use {
                try {
                    val pages = pages(data, first, limit, reply::cancelled)
                    if (!reply.cancelled()) reply.finish(pages)
                } finally { data.fill(0) }
            }
        }
    }

    internal suspend fun pages(
        data: ByteArray, first: UInt, limit: UInt, cancelled: () -> Boolean,
    ): List<ScannedPage> {
        if (first !in 1u..100u || limit !in 1u..4u || cancelled()) return emptyList()
        return app.withWorker(PageService::class.java) { renderer ->
            val decoder = IPageDecoder.Stub.asInterface(renderer)
            app.withWorker(TextService::class.java) { ocr ->
                val reader = ITextReader.Stub.asInterface(ocr)
                app.withCopy(data) { copy ->
                    val results = mutableListOf<ScannedPage>()
                    for (index in first.toInt() - 1 until first.toInt() - 1 + limit.toInt()) {
                        if (cancelled()) return@withCopy emptyList()
                        val page = decoder.render(copy, true, index, true) { pixels, width, height, count, layer ->
                            require(count in 1..100)
                            val lines = if (cancelled()) null else readLines(reader, pixels, width, height)
                            ScannedPage((index + 1).toUInt(), count.toUInt(), layer, lines != null,
                                "", emptyList(), lines.orEmpty())
                        } ?: return@withCopy emptyList()
                        results.add(page)
                        if (page.page == page.pageCount) break
                    }
                    results
                }
            }
        }.orEmpty()
    }

    private fun readLines(reader: ITextReader, pixels: SharedMemory, width: Int, height: Int): List<ScanLine>? {
        return try {
            val result = reader.recognize(pixels, width, height) ?: return null
            val text = result.getStringArrayList("lines") ?: return null
            val positions = result.getFloatArray("positions") ?: return null
            if (positions.size != text.size * 3) return null
            text.mapIndexed { i, value ->
                ScanLine(positions[i * 3], positions[i * 3 + 1], positions[i * 3 + 2], value)
            }
        } catch (_: Exception) { null }
    }
}
