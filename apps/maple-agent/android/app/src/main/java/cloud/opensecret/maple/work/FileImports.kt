package cloud.opensecret.maple.work

import android.content.ContentResolver
import android.content.Context
import android.graphics.Bitmap
import android.net.Uri
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.compose.runtime.*
import java.io.File
import java.io.InputStream
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.first
import uniffi.maple_work_mobile.*

private const val fileLimit = 30 * 1024 * 1024
private const val imageLimit = 10 * 1024 * 1024
private val webImages = mapOf("image/jpeg" to "jpg", "image/png" to "png", "image/gif" to "gif", "image/webp" to "webp")
private val mediaType = Regex("[a-z0-9.+_-]+/[a-z0-9.+_-]+")

internal suspend fun copySelection(input: InputStream, target: File, limit: Int) {
    val buffer = ByteArray(64 * 1024)
    var total = 0
    try {
        target.outputStream().use { out ->
            while (true) {
                currentCoroutineContext().ensureActive()
                val size = input.read(buffer, 0, minOf(buffer.size, limit - total + 1))
                if (size < 0) break
                require(size in 1..(limit - total))
                out.write(buffer, 0, size)
                total += size
            }
        }
    } finally { buffer.fill(0) }
}

/** Never open a picker-supplied filesystem path or use displayName as a
 * path. Validate the actual byte count even when the provider reports a
 * smaller size. The Rust object holds its own descriptor after unlink. */
internal suspend fun pickedFile(context: Context, uri: Uri, photo: Boolean, scratch: File): PickedFile {
    require(uri.scheme == ContentResolver.SCHEME_CONTENT && !uri.authority.isNullOrBlank())
    val resolver = context.contentResolver
    val columns = arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
    val name = resolver.query(uri, columns, null, null, null)?.use { cursor ->
        if (!cursor.moveToFirst()) return@use null
        val index = cursor.getColumnIndex(OpenableColumns.SIZE)
        if (index >= 0 && !cursor.isNull(index)) require(cursor.getLong(index) <= fileLimit)
        cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 }?.let(cursor::getString)
    } ?: "Attachment"
    val extension = name.substringAfterLast('.', "").lowercase()
    val inferred = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension)
    val type = resolver.getType(uri)?.lowercase()?.takeIf { it.length <= 128 && mediaType.matches(it) }
        ?.takeUnless { it == "application/octet-stream" } ?: inferred ?: "application/octet-stream"
    val image = type.startsWith("image/")
    require(!photo || image)
    val folder = privateDirectory(scratch)
    try {
        val original = File(folder, "selection")
        val limit = if (type in webImages) imageLimit else fileLimit
        checkNotNull(resolver.openInputStream(uri)).use { copySelection(it, original, limit) }
        val base = if (photo) "Photo" else name.substringBeforeLast('.').ifBlank { "Attachment" }
        if (image && type !in webImages) {
            // HEIF / AVIF are common camera formats. Use the same isolated,
            // dimension-limited decoder that handles remote image previews.
            val converted = File(folder, "converted")
            val bitmap = checkNotNull(readPage(context, original, false, 0)).image
            try {
                converted.outputStream().use { check(bitmap.compress(Bitmap.CompressFormat.JPEG, 93, it)) }
            } finally { bitmap.recycle() }
            return checkNotNull(prepareAttachment(converted.path, base + ".jpg", "image/jpeg"))
        }
        val leaf = if (image) base + "." + webImages.getValue(type) else name
        return checkNotNull(prepareAttachment(original.path, leaf, type))
    } finally { folder.deleteRecursively() }
}

/** Picker callbacks may run after rotation or before a foreground join
 * completes. Keep the request in process memory only. A cold start has
 * no pending selection, even if Android redelivers an Activity result. */
internal class FileImports(
    private val app: Context,
    private val work: WorkClient,
    private val scope: CoroutineScope,
) {
    private val scratch = File(app.cacheDir, "work-upload")
    private val cleanup = scope.launch(Dispatchers.IO) { scratch.deleteRecursively() }
    private var waiting: ULong? = null
    var preparing by mutableStateOf<ULong?>(null)
        private set
    var failed by mutableStateOf<ULong?>(null)
        private set

    fun dismiss() { failed = null }

    fun pick(draft: ULong, start: () -> Unit) {
        if (preparing != null) return
        waiting = draft
        failed = null
        try {
            start()
        } catch (_: Exception) {
            waiting = null
            failed = draft
        }
    }

    fun receive(uris: List<Uri>, photo: Boolean) {
        val draft = waiting ?: return
        waiting = null
        if (uris.isEmpty()) return
        preparing = draft
        scope.launch {
            val handles = mutableListOf<PickedFile>()
            try {
                val prior = work.frames.value.state?.chat
                check(prior != null && prior.draftScope == draft && uris.size <= 10 - prior.attachments.size)
                cleanup.join()
                withContext(Dispatchers.IO) {
                    uris.forEach { handles.add(pickedFile(app, it, photo, scratch)) }
                }
                val view = withTimeoutOrNull(30_000) {
                    work.frames.first { it.state?.resuming != true && it.state?.busy != true }.state
                }
                val chat = view?.chat
                check(view != null && chat != null && chat.canSend && chat.draftScope == draft &&
                    view.panel == null && chat.attachments.size + handles.size <= 10)
                check(work.dispatch(view, Intent.Attach(chat.editor, handles)))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                failed = draft
            } finally {
                handles.forEach { it.close() }
                preparing = null
            }
        }
    }
}
