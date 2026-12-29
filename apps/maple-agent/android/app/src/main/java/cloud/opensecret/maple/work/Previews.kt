package cloud.opensecret.maple.work

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.system.Os
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import java.util.UUID
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.*
import uniffi.maple_work_mobile.FileStream
import uniffi.maple_work_mobile.Panel
import uniffi.maple_work_mobile.ToolReport

class ShareProvider : FileProvider() {
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw SecurityException("Read-only preview")
        return super.openFile(uri, mode) ?: throw java.io.FileNotFoundException()
    }
}

internal data class PreviewState(
    val sequence: ULong = 0u,
    val progress: Float = 0f,
    val failed: Boolean = false,
    val report: ToolReport? = null,
    val file: File? = null,
    val type: String = "",
    val text: String? = null,
)

private fun File.mime(): String = MimeTypeMap.getSingleton()
    .getMimeTypeFromExtension(extension.lowercase()) ?: "application/octet-stream"

internal fun privateDirectory(root: File): File {
    check(root.isDirectory || root.mkdirs())
    return File(root, UUID.randomUUID().toString()).also { check(it.mkdir()) }
}

/** Keep a single reader across recompositions and rotations. Any real
 * navigation, logout or suspension cancels it. Never hold a partial
 * download in a UI frame or put one under a FileProvider root. */
internal class Previews(private val app: Context, private val scope: CoroutineScope, frames: StateFlow<Screen>) {
    private val scratch = File(app.cacheDir, "work-preview")
    private val shares = File(app.cacheDir, "work-shares")
    private val mutable = MutableStateFlow(PreviewState())
    val current = mutable.asStateFlow()

    init {
        scope.launch(Dispatchers.IO) {
            scratch.deleteRecursively()
            shares.deleteRecursively()
            frames.distinctUntilChangedBy { it.preview }.collectLatest { screen ->
                val id = screen.preview
                if (id == 0uL) return@collectLatest
                mutable.value = PreviewState(id)
                var temp: File? = null
                try {
                    val ready = try {
                        when (val panel = screen.state?.panel) {
                            is Panel.FullOutput -> {
                                val report = onWorker { panel.reader.read() }
                                PreviewState(id, failed = report == null, report = report)
                            }
                            is Panel.Preview -> {
                                val dir = privateDirectory(scratch)
                                temp = dir
                                receive(panel.stream, dir, id)
                            }
                            else -> return@collectLatest
                        }
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (_: Exception) {
                        PreviewState(id, failed = true)
                    }
                    if (ready.failed) temp?.deleteRecursively()
                    mutable.value = ready
                    awaitCancellation()
                } finally {
                    mutable.value = PreviewState()
                    temp?.deleteRecursively()
                }
            }
        }
    }

    private suspend fun receive(reader: FileStream, folder: File, id: ULong): PreviewState {
        val part = File(folder, "incomplete")
        var received = 0L
        val name = part.outputStream().buffered().use { output ->
            var name: String? = null
            while (name == null) {
                val next = onWorker { reader.nextPart() } ?: throw IOException()
                require(next.total <= 100uL * 1024u * 1024u)
                received += next.bytes.size
                require(received <= next.total.toLong())
                output.write(next.bytes)
                if (next.done) {
                    require(received == next.total.toLong() && next.name !in listOf("", ".", ".."))
                    require(File(next.name).name == next.name)
                    name = next.name
                } else {
                    mutable.value = PreviewState(id, progress = received.toFloat() / next.total.toLong().coerceAtLeast(1))
                }
            }
            name
        }
        val file = File(folder, name)
        check(file == part || part.renameTo(file))
        val mime = file.mime()
        val text = if (received <= 1024 * 1024 && mime != "application/pdf" && !mime.startsWith("image/")) {
            try {
                file.readBytes().decodeToString(throwOnInvalidSequence = true).takeUnless { it.contains('\u0000') }
            } catch (_: java.nio.charset.CharacterCodingException) { null }
        } else null
        return PreviewState(id, progress = 1f, file = file, text = text, type = mime)
    }

    /** A deliberate Share creates a separate expiring read-only link.
     * Closing the original preview must not interrupt the chosen recipient. */
    fun share(activity: Activity, view: PreviewState): Boolean {
        val file = view.file ?: return false
        if (view !== current.value) return false
        var temp: File? = null
        try {
            val directory = privateDirectory(shares)
            temp = directory
            val link = File(directory, file.name)
            Os.link(file.absolutePath, link.absolutePath)
            val uri = FileProvider.getUriForFile(app, app.packageName + ".share", link)
            val send = Intent(Intent.ACTION_SEND).apply {
                type = view.type
                putExtra(Intent.EXTRA_STREAM, uri)
                clipData = ClipData.newUri(app.contentResolver, file.name, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            activity.startActivity(Intent.createChooser(send, null))
            scope.launch(Dispatchers.IO) {
                delay(10 * 60_000L)
                directory.deleteRecursively()
            }
            temp = null
            return true
        } catch (_: ActivityNotFoundException) {
            return false
        } catch (_: Exception) {
            return false
        } finally { temp?.deleteRecursively() }
    }
}
