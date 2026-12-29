package cloud.opensecret.maple.work

import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.pdf.PdfDocument
import android.media.ExifInterface
import androidx.core.content.FileProvider
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import java.io.File
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class PhonePageReaderTest {
    private val context get() = InstrumentationRegistry.getInstrumentation().targetContext

    // Draw the invoice into a bitmap first. A selectable header alone must
    // never be mistaken for the contents of the second page.
    private fun statement(): ByteArray {
        val pdf = PdfDocument()
        try {
            val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { textSize = 36f }
            val first = pdf.startPage(PdfDocument.PageInfo.Builder(720, 960, 1).create())
            first.canvas.drawText("Cover sheet", 64f, 80f, paint)
            pdf.finishPage(first)
            val second = pdf.startPage(PdfDocument.PageInfo.Builder(720, 960, 2).create())
            second.canvas.drawText("December", 64f, 80f, paint)
            val bitmap = Bitmap.createBitmap(720, 480, Bitmap.Config.ARGB_8888)
            Canvas(bitmap).apply {
                drawColor(Color.WHITE)
                drawText("Hotel refund", 64f, 94f, paint)
                drawText("55.18", 530f, 94f, paint)
                drawText("Hotel refund", 64f, 174f, paint)
                drawText("55.18", 530f, 174f, paint)
            }
            second.canvas.drawBitmap(bitmap, 0f, 140f, null)
            pdf.finishPage(second)
            return ByteArrayOutputStream().use { output ->
                pdf.writeTo(output)
                bitmap.recycle()
                output.toByteArray()
            }
        } finally { pdf.close() }
    }

    @Test fun theBundledReaderFindsBothRefundsOnTheSelectedPage() = runBlocking {
        val data = statement()
        val reader = DevicePageReader(context)
        val page = reader.pages(data, 2u, 1u) { false }.single()
        assertEquals(2u, page.page)
        assertEquals(2u, page.pageCount)
        assertTrue(page.complete)
        assertFalse(page.native.orEmpty().contains("55.18"))
        assertEquals(2, page.lines.count { it.text.contains("55.18") })
        assertFalse(page.lines.any { it.text.contains("Cover") })
        assertTrue(reader.pages(data, 1u, 4u) { true }.isEmpty())
        assertTrue(reader.pages(data, 3u, 1u) { false }.isEmpty())
        assertTrue(reader.pages(byteArrayOf(0), 1u, 4u) { false }.isEmpty())
    }

    @Test fun phonePhotosAreReencodedWithoutExtraDataAndFlattenedOnWhite() = runBlocking {
        val marker = "sample-extra-field"
        val bitmap = Bitmap.createBitmap(2800, 1400, Bitmap.Config.ARGB_8888)
        Canvas(bitmap).drawRect(10f, 10f, 1200f, 1200f, Paint().apply { color = Color.BLUE })
        val source = ByteArrayOutputStream().use { out ->
            assertTrue(bitmap.compress(Bitmap.CompressFormat.PNG, 100, out))
            bitmap.recycle()
            out.write(marker.toByteArray())
            out.toByteArray()
        }
        val folder = privateDirectory(File(context.cacheDir, "work-shares"))
        val jpeg = try {
            val file = File(folder, "receipt.png").apply { writeBytes(source) }
            val uri = FileProvider.getUriForFile(context, context.packageName + ".share", file)
            val fromFiles = phoneSelection(context, listOf(uri), photo = false).single()
            assertEquals("receipt.jpg", fromFiles.name)
            val fromPhotos = phoneSelection(context, listOf(uri), photo = true).single()
            assertTrue(fromPhotos.name.startsWith("Photo-") && fromPhotos.name.endsWith(".jpg"))
            assertArrayEquals(fromFiles.data, fromPhotos.data)
            assertArrayEquals(source, file.readBytes())
            fromFiles.data
        } finally { folder.deleteRecursively() }
        assertFalse(String(jpeg, Charsets.ISO_8859_1).contains(marker))
        val options = BitmapFactory.Options()
        val frame = requireNotNull(BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, options))
        assertEquals("image/jpeg", options.outMimeType)
        assertEquals(2048, frame.width)
        assertEquals(1024, frame.height)
        assertTrue(Color.blue(frame.getPixel(100, 100)) > 245)
        assertTrue(Color.red(frame.getPixel(100, 100)) < 10)
        assertTrue(Color.red(frame.getPixel(1820, 890)) > 245)
        frame.recycle()
        assertNull(context.phoneImage(byteArrayOf(1)))
    }

    @Test fun phonePhotosApplyTheCameraRotationAndRemoveLocation() = runBlocking {
        val file = File.createTempFile("rotation", ".jpg", context.cacheDir)
        try {
            val frame = Bitmap.createBitmap(3072, 1536, Bitmap.Config.ARGB_8888)
            frame.eraseColor(Color.WHITE)
            Canvas(frame).drawRect(0f, 0f, 1536f, 1536f, Paint().apply { color = Color.BLUE })
            file.outputStream().use { check(frame.compress(Bitmap.CompressFormat.JPEG, 90, it)) }
            frame.recycle()
            ExifInterface(file.absolutePath).apply {
                setAttribute(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_ROTATE_90.toString())
                setAttribute(ExifInterface.TAG_GPS_LATITUDE_REF, "N")
                setAttribute(ExifInterface.TAG_GPS_LATITUDE, "16/1,0/1,0/1")
                setAttribute(ExifInterface.TAG_MODEL, "Test Camera")
                saveAttributes()
            }
            assertNotNull(ExifInterface(file.absolutePath).getAttribute(ExifInterface.TAG_GPS_LATITUDE))
            val jpeg = requireNotNull(context.phoneImage(file.readBytes()))
            val tags = ExifInterface(jpeg.inputStream())
            assertNull(tags.getAttribute(ExifInterface.TAG_GPS_LATITUDE))
            assertNull(tags.getAttribute(ExifInterface.TAG_MODEL))
            val upright = requireNotNull(BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size))
            assertEquals(1024, upright.width)
            assertEquals(2048, upright.height)
            assertTrue(Color.red(upright.getPixel(512, 512)) < 10)
            assertTrue(Color.red(upright.getPixel(512, 1536)) > 245)
            upright.recycle()
        } finally { file.delete() }
    }

    @Suppress("DEPRECATION")
    @Test fun workersArePrivateAndAnalyticsEntryPointsStayAbsentFromTheInstalledApp() {
        val flags = PackageManager.GET_PROVIDERS or PackageManager.GET_SERVICES or
            PackageManager.GET_RECEIVERS or PackageManager.MATCH_DISABLED_COMPONENTS
        val info = context.packageManager.getPackageInfo(context.packageName, flags)
        val components = info.providers.orEmpty().map { it.name } +
            info.services.orEmpty().map { it.name } + info.receivers.orEmpty().map { it.name }
        assertFalse(components.any {
            it.endsWith(".MlKitInitProvider") || it.startsWith("com.google.android.datatransport.")
        })
        for ((type, process) in listOf(PageService::class.java to ":page", TextService::class.java to ":ocr")) {
            val service = info.services!!.single { it.name == type.name }
            assertFalse(service.exported)
            assertEquals(context.packageName + process, service.processName)
        }
    }
}
