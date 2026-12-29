package cloud.opensecret.maple.work

import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.pdf.PdfDocument
import androidx.core.content.FileProvider
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class PreviewTest {
    private val context get() = InstrumentationRegistry.getInstrumentation().targetContext

    @Test fun isolatedDecoderReadsOnlyTheRequestedPageAndRejectsBrokenData() = runBlocking {
        val folder = privateDirectory(context.cacheDir)
        try {
            val png = File(folder, "sample.png")
            val bitmap = Bitmap.createBitmap(64, 116, Bitmap.Config.ARGB_8888)
            bitmap.eraseColor(Color.BLUE)
            png.outputStream().use { assertTrue(bitmap.compress(Bitmap.CompressFormat.PNG, 100, it)) }
            val image = requireNotNull(readPage(context, png, false, 0))
            assertEquals(1, image.pages)
            assertEquals(116, image.image.height)
            assertEquals(Color.BLUE, image.image.getPixel(11, 24))
            val pdf = File(folder, "sample.pdf")
            val document = PdfDocument()
            try {
                listOf(Color.RED, Color.GREEN).forEachIndexed { number, color ->
                    val page = document.startPage(PdfDocument.PageInfo.Builder(100, 200, number + 1).create())
                    page.canvas.drawColor(color)
                    document.finishPage(page)
                }
                pdf.outputStream().use { document.writeTo(it) }
            } finally { document.close() }
            val rendered = requireNotNull(readPage(context, pdf, true, 1))
            assertEquals(2, rendered.pages)
            assertEquals(2048, rendered.image.height)
            assertEquals(Color.GREEN, rendered.image.getPixel(48, 1000))
            assertNull(readPage(context, pdf, true, 2))
            assertNull(readPage(context, png, true, 0))
        } finally { folder.deleteRecursively() }
        Unit
    }

    @Test fun sharingIsLimitedToTheExplicitShareFolder() {
        val cache = context.cacheDir
        val elsewhere = privateDirectory(File(cache, "work-upload"))
        val share = privateDirectory(File(cache, "work-shares"))
        val authority = context.packageName + ".share"
        try {
            val source = File(elsewhere, "example.txt").apply { writeText("hello") }
            val outside = runCatching { FileProvider.getUriForFile(context, authority, source) }
            assertTrue(outside.isFailure)
            val copy = source.copyTo(File(share, source.name))
            val link = FileProvider.getUriForFile(context, authority, copy)
            assertEquals("hello", context.contentResolver.openInputStream(link)?.bufferedReader()?.use { it.readText() })
            assertTrue(runCatching { context.contentResolver.openOutputStream(link)?.close() }.isFailure)
        } finally {
            share.deleteRecursively()
            elsewhere.deleteRecursively()
        }
    }

    @Test fun chunkedTextKeepsAnEmojiCrossingAnItemBoundary() {
        val text = "z".repeat(4095) + "😊" + "x".repeat(12287)
        val parts = (0..3).map { textPart(text, it) }
        assertFalse(parts[1].first().isLowSurrogate())
        assertEquals(text, parts.joinToString(""))
    }
}
