package com.anonlisten.hollow

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.activity.result.ActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.fragment.app.FragmentActivity
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import java.io.IOException
import java.io.OutputStream
import java.util.concurrent.Executors

/**
 * The system's Save sheet (attachment_export.dart). It makes the document first and Dart then
 * writes the decrypted bytes straight into it, a piece at a time: the file picker plugin puts
 * a whole video on the Java heap, and a copy in our cache folder would outlive a kill, where
 * no wipe finds it.
 *
 * The system creates the document empty, so one whose Save never finishes is deleted: by
 * `drop`, when its answer finds a new process, or at the next start. That last one needs a
 * persisted grant, which doubles as the list of unfinished Saves; nothing else here takes one.
 *
 * Built with the activity: a result can only be asked for by what registers before it starts.
 */
class SaveSheet(private val activity: FragmentActivity) {
    private var asked: MethodChannel.Result? = null

    /** The document being written. Off the main thread [document] and [out] belong to [worker]. */
    @Volatile
    private var document: Uri? = null
    private var out: OutputStream? = null
    private val worker = Executors.newSingleThreadExecutor()

    private val resolver get() = activity.contentResolver

    private val sheet = activity.registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()) { onClosed(it) }

    fun register(messenger: BinaryMessenger) {
        worker.execute { resolver.persistedUriPermissions.forEach { delete(it.uri) } }
        MethodChannel(messenger, "hollow/save_sheet").setMethodCallHandler { call, result ->
            when (call.method) {
                "pick" -> pick(call.argument<String>("name")!!, result)
                "write" -> work(result) { opened().write(call.arguments as ByteArray) }
                "finish" -> work(result) {
                    opened().close()
                    release(document!!)
                    letGo()
                }
                "drop" -> work(result) {
                    runCatching { out?.close() }
                    document?.let { if (isOurs(it)) delete(it) else release(it) }
                    letGo()
                }
                else -> result.notImplemented()
            }
        }
    }

    private fun work(result: MethodChannel.Result, job: () -> Unit) = worker.execute {
        val failure = runCatching(job).exceptionOrNull()
        activity.runOnUiThread {
            if (failure == null) result.success(null)
            else result.error("save_failed", failure.message, null)
        }
    }

    private fun pick(name: String, result: MethodChannel.Result) {
        if (asked != null || document != null) {
            return result.error("busy", "Another file is still being saved", null)
        }
        // The type must match the name: the sheet adds an extension of its own otherwise.
        val type = MimeTypeMap.getSingleton()
            .getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase())
        asked = result
        try {
            sheet.launch(Intent(Intent.ACTION_CREATE_DOCUMENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                .setType(type ?: "application/octet-stream")
                .putExtra(Intent.EXTRA_TITLE, name))
        } catch (e: ActivityNotFoundException) {
            asked = null
            result.error("no_sheet", e.message, null)
        }
    }

    private fun onClosed(answer: ActivityResult) {
        val waiting = asked
        asked = null
        val target = answer.data?.data?.takeIf { answer.resultCode == Activity.RESULT_OK }
        if (target == null) {
            waiting?.success(null)
            return
        }
        worker.execute {
            // A file the person chose to replace keeps its content until the first piece.
            val blank = isBlank(target)
            if (waiting == null) {
                if (blank) delete(target)
                return@execute
            }
            if (blank) claim(target)
            document = target
            activity.runOnUiThread { waiting.success(target.toString()) }
        }
    }

    /** Emptied first where the provider can: plain "w" leaves the tail of a longer file replaced. */
    private fun opened(): OutputStream = out ?: run {
        val target = document ?: throw IOException("No document is open")
        claim(target)
        val stream = runCatching { resolver.openOutputStream(target, "wt") }.getOrNull()
            ?: resolver.openOutputStream(target, "w")
            ?: throw IOException("The folder gave no file to write")
        stream.also { out = it }
    }

    private fun letGo() {
        out = null
        document = null
    }

    private fun claim(target: Uri) {
        runCatching { resolver.takePersistableUriPermission(target, Intent.FLAG_GRANT_WRITE_URI_PERMISSION) }
    }

    private fun release(target: Uri) {
        runCatching { resolver.releasePersistableUriPermission(target, Intent.FLAG_GRANT_WRITE_URI_PERMISSION) }
    }

    /** Whether [target] holds nothing but what this Save put there. */
    private fun isOurs(target: Uri) = out != null || isBlank(target)

    private fun delete(target: Uri) {
        runCatching { DocumentsContract.deleteDocument(resolver, target) }
        release(target)
    }

    private fun isBlank(target: Uri): Boolean = runCatching {
        resolver.query(target, arrayOf(OpenableColumns.SIZE), null, null, null)?.use {
            it.moveToFirst() && !it.isNull(0) && it.getLong(0) == 0L
        }
    }.getOrNull() == true
}
