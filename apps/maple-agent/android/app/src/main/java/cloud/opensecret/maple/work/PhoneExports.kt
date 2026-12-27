package cloud.opensecret.maple.work

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import androidx.compose.runtime.*
import java.io.FileInputStream
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.first
import uniffi.maple_work_mobile.PhoneDocument
import uniffi.maple_work_mobile.WorkState

/** Only the native preview can start an export. The agent never gets a
 * destination or a provider grant. Keep one open descriptor while the
 * system sheet backgrounds Work and the preview directory is removed. */
internal class PhoneExports(
    private val app: Context,
    private val work: WorkClient,
    private val scope: CoroutineScope,
) {
    private data class Request(
        val session: ULong,
        val chat: String,
        val document: PhoneDocument,
        val input: FileInputStream,
    ) {
        fun current(state: WorkState?) = state != null && !state.resuming &&
            state.sessionScope == session && state.chat?.id == chat &&
            state.phone?.documents?.any { it.id == document.id } == true
    }

    private var pending: Request? = null
    var busy by mutableStateOf(false)
        private set
    var saved by mutableStateOf<Boolean?>(null)
        private set

    fun dismiss() { saved = null }

    fun begin(preview: PreviewState, start: (Intent) -> Unit) {
        if (busy) return
        val state = work.frames.value.state ?: return
        val chat = state.chat ?: return
        val file = preview.file ?: return
        val doc = state.phone?.documents?.singleOrNull { it.name == file.name } ?: return
        if (state.busy || state.resuming || preview !== work.previews.current.value ||
            preview.sequence != work.frames.value.preview) return
        busy = true
        saved = null
        try {
            pending = Request(state.sessionScope, chat.id, doc, file.inputStream())
            start(Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = preview.type
                putExtra(Intent.EXTRA_TITLE, doc.name)
            })
        } catch (_: Exception) {
            finish(null)
            saved = false
        }
    }

    fun finish(uri: Uri?) {
        val request = pending
        pending = null
        if (request == null) {
            // A process restart cannot reconstruct the user's choice of file.
            if (uri != null) saved = false
            busy = false
            return
        }
        scope.launch {
            try {
                request.input.use { input ->
                    if (uri == null) return@launch
                    require(uri.scheme == ContentResolver.SCHEME_CONTENT &&
                        DocumentsContract.isDocumentUri(app, uri) && uri.authority != app.packageName + ".share")
                    val frame = withTimeoutOrNull(30_000) {
                        work.frames.first { it.state?.resuming == false && it.state?.busy == false }
                    }
                    check(request.current(frame?.state))
                    withContext(Dispatchers.IO) {
                        check(request.current(work.frames.value.state))
                        check(input.channel.size().toULong() == request.document.size)
                        checkNotNull(app.contentResolver.openOutputStream(uri, "wt")).use { out ->
                            copySelection(input, out, request.document.size.toInt())
                        }
                    }
                    saved = true
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                saved = false
            } finally { busy = false }
        }
    }
}
