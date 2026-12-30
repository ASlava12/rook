package dev.rook.rook_app

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import io.flutter.plugin.common.MethodChannel
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.util.concurrent.Executors

/** Only the URI waits for unlock. Never persist the grant or copy into cacheDir. */
internal class InboxPicker(private val activity: Activity, private val owner: OwnerAccess) {
    private val worker = Executors.newSingleThreadExecutor()
    private var pending: MethodChannel.Result? = null
    private var selected: Uri? = null
    private val requestCode = 8461

    @Suppress("DEPRECATION")
    fun open(result: MethodChannel.Result) {
        if (pending != null) {
            result.error("busy","Выбор файла уже открыт.",null)
            return
        }
        pending = result
        try {
            activity.startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = "*/*"
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }, requestCode)
        } catch (_: Exception) {
            pending = null
            result.error("picker","Не удалось открыть выбор файла.",null)
        }
    }

    fun accept(code: Int, status: Int, data: Intent?): Boolean {
        if (code != requestCode) return false
        val result = pending ?: return true
        val uri = data?.data
        if (status != Activity.RESULT_OK || uri?.scheme != "content") {
            pending = null
            result.success(null)
        } else {
            selected = uri
            resumeIfUnlocked()
        }
        return true
    }

    fun resumeIfUnlocked() {
        val uri = selected ?: return
        val result = pending ?: return
        val grant = owner.current() ?: return
        selected = null
        worker.execute {
            val value = runCatching {
                val resolver = activity.contentResolver
                val fields = arrayOf(OpenableColumns.DISPLAY_NAME,OpenableColumns.SIZE)
                val label = resolver.query(uri, fields, null,null,null)?.use { c ->
                    if (!c.moveToFirst()) return@use null
                    val size = c.getColumnIndex(OpenableColumns.SIZE)
                    if (size >= 0 && !c.isNull(size) && c.getLong(size) > LIMIT) throw TooLarge()
                    val name = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (name < 0) null else c.getString(name)
                }
                check(owner.current() === grant)
                val bytes = requireNotNull(resolver.openInputStream(uri)).use { input ->
                    bounded(input) { check(owner.current() === grant) }
                }
                mapOf("name" to (label?.take(256) ?: "Файл"), "bytes" to bytes)
            }
            activity.runOnUiThread {
                if (pending !== result) return@runOnUiThread
                pending = null
                when {
                    owner.current() !== grant -> result.error("locked","Выберите файл заново.",null)
                    value.exceptionOrNull() is TooLarge -> result.error("size","Максимальный размер — 8 МиБ.",null)
                    value.isFailure -> result.error("read","Не удалось прочитать файл.",null)
                    else -> result.success(value.getOrNull())
                }
            }
        }
    }

    fun destroy() {
        selected = null
        pending = null
        worker.shutdownNow()
    }

    internal class TooLarge : Exception()

    companion object {
        const val LIMIT = 8 * 1024 * 1024

        // Providers can omit or understate the size. Read at most one extra byte.
        fun bounded(input: InputStream, checkAccess: () -> Unit): ByteArray {
            val bytes = ByteArrayOutputStream()
            val block = ByteArray(64 * 1024)
            while (true) {
                checkAccess()
                val count = input.read(block,0,minOf(block.size,LIMIT+1-bytes.size()))
                if (count < 0) return bytes.toByteArray()
                check(count > 0)
                if (bytes.size()+count > LIMIT) throw TooLarge()
                bytes.write(block,0,count)
            }
        }
    }
}
