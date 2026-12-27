package cloud.opensecret.maple.work

import android.content.ContentResolver
import android.content.Context
import android.graphics.Bitmap
import android.net.Uri
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.compose.runtime.*
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.OutputStream
import java.io.InputStream
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.first
import uniffi.maple_work_mobile.*

private const val fileLimit = 30 * 1024 * 1024
private const val imageLimit = 10 * 1024 * 1024
private val webImages = mapOf("image/jpeg" to "jpg", "image/png" to "png", "image/gif" to "gif", "image/webp" to "webp")
private val mediaType = Regex("[a-z0-9.+_-]+/[a-z0-9.+_-]+")

internal suspend fun copySelection(input: InputStream, target: File, limit: Int) {
    target.outputStream().use { copySelection(input, it, limit) }
}

internal suspend fun copySelection(input: InputStream, out: OutputStream, limit: Int) {
    val buffer = ByteArray(64 * 1024)
    var total = 0
    try {
        while (true) {
            currentCoroutineContext().ensureActive()
            val size = input.read(buffer, 0, minOf(buffer.size, limit - total + 1))
            if (size < 0) break
            require(size in 1..(limit - total))
            out.write(buffer, 0, size)
            total += size
        }
    } finally { buffer.fill(0) }
}

private fun displayName(resolver: ContentResolver, uri: Uri, limit: Int): String? {
    require(uri.scheme == ContentResolver.SCHEME_CONTENT && !uri.authority.isNullOrBlank())
    val columns = arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
    return resolver.query(uri, columns, null, null, null)?.use { cursor ->
        if (!cursor.moveToFirst()) return@use null
        val index = cursor.getColumnIndex(OpenableColumns.SIZE)
        if (index >= 0 && !cursor.isNull(index)) require(cursor.getLong(index) <= limit)
        cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 }?.let(cursor::getString)
    }
}

// A phone chat gets an in-memory snapshot. Never retain a provider grant,
// write a scratch file, or hand the URI to the model or the interpreter.
internal suspend fun phoneSelection(context: Context, uris: List<Uri>, photo: Boolean): List<PhoneSource> {
    require(uris.size in 1..12)
    val resolver = context.contentResolver
    var remaining = 12 * 1024 * 1024
    return uris.map { uri ->
        val name = displayName(resolver, uri, fileLimit)
        val ext = name?.substringAfterLast('.', "")?.lowercase()
        val image = photo || resolver.getType(uri)?.startsWith("image/") == true ||
            (ext != null && MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)?.startsWith("image/") == true)
        val limit = minOf(6 * 1024 * 1024, remaining)
        val out = ByteArrayOutputStream()
        checkNotNull(resolver.openInputStream(uri)).use { copySelection(it, out, if (image) fileLimit else limit) }
        require(out.size() > 0)
        val copy = out.toByteArray()
        val source = if (image) {
            val base = if (photo || name.isNullOrBlank()) "Photo-" + java.util.UUID.randomUUID().toString().take(8)
                else name.substringBeforeLast('.')
            val bytes = try { checkNotNull(context.phoneImage(copy)) } finally { copy.fill(0) }
            PhoneSource("$base.jpg", bytes, emptyList())
        } else PhoneSource(checkNotNull(name), copy, emptyList())
        require(source.data.size in 1..limit)
        remaining -= source.data.size
        source
    }
}

/** Never open a picker-supplied filesystem path or use displayName as a
 * path. Validate the actual byte count even when the provider reports a
 * smaller size. The Rust object holds its own descriptor after unlink. */
internal suspend fun pickedFile(context: Context, uri: Uri, photo: Boolean, scratch: File): PickedFile {
    val resolver = context.contentResolver
    val name = displayName(resolver, uri, fileLimit) ?: "Attachment"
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
    private data class Destination(val draft: ULong, val phone: String?)
    private var waiting: Destination? = null
    var preparing by mutableStateOf<ULong?>(null)
        private set
    var failed by mutableStateOf<ULong?>(null)
        private set

    fun dismiss() { failed = null }

    fun pick(draft: ULong, phone: String? = null, start: () -> Unit) {
        if (preparing != null) return
        waiting = Destination(draft, phone)
        failed = null
        try {
            start()
        } catch (_: Exception) {
            waiting = null
            failed = draft
        }
    }

    fun receive(uris: List<Uri>, photo: Boolean, phone: Boolean = false) {
        val destination = waiting ?: return
        if (phone != (destination.phone != null)) return
        val draft = destination.draft
        waiting = null
        if (uris.isEmpty()) return
        preparing = draft
        scope.launch {
            val handles = mutableListOf<PickedFile>()
            try {
                val before = work.frames.value.state
                val prior = before?.chat
                check(before != null && prior != null && prior.draftScope == draft)
                val sources = if (destination.phone != null) {
                    val local = checkNotNull(before.phone)
                    check(prior.id == destination.phone && uris.size <= 12 - local.documents.size)
                    withContext(Dispatchers.IO) { phoneSelection(app, uris, photo) }
                } else {
                    check(before.phone == null && uris.size <= 10 - prior.attachments.size)
                    cleanup.join()
                    withContext(Dispatchers.IO) {
                        uris.forEach { handles.add(pickedFile(app, it, photo, scratch)) }
                    }
                    null
                }
                val view = withTimeoutOrNull(30_000) {
                    work.frames.first { frame ->
                        val state = frame.state ?: return@first false
                        if (state.resuming || state.busy) return@first false
                        // The picker can return before a fresh model catalog.
                        !phone || state.chat?.draftScope != draft || state.chat?.canSend == true ||
                            state.phone?.notice != null
                    }.state
                }
                val chat = view?.chat
                check(view != null && chat != null && chat.canSend && chat.draftScope == draft && view.panel == null)
                if (sources != null) {
                    check(view.phone != null && chat.id == destination.phone)
                    check(work.dispatch(view, Intent.PickPhoneFiles(chat.id, chat.editor, sources)))
                } else {
                    check(view.phone == null && chat.attachments.size + handles.size <= 10)
                    check(work.dispatch(view, Intent.Attach(chat.editor, handles)))
                }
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
