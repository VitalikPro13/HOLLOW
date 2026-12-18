package com.anonlisten.hollow

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.ext.SdkExtensions
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.activity.result.ActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.fragment.app.FragmentActivity
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.Executors

/**
 * The composer's "Photo or video" row: the system photo picker (`ACTION_PICK_IMAGES`, pictures
 * and videos with their thumbnails), where the file picker plugin could only offer the documents
 * browser or pictures alone. Asked for by its own action, so the system picker and its fallback
 * are ours to name: where there is no system picker, the documents browser filtered to pictures
 * and videos.
 * Each pick is copied by stream into `<cache>/file_picker/<ms>/`, the folder Dart's
 * `PickedCopies` deletes from. The copy counts its own bytes and stops past `maxBytes` (a
 * provider's SIZE can be missing or wrong): such a pick comes back with no path and a size over
 * the cap, for Dart to refuse by its size; one that fails comes back `failed`, for Dart to say so.
 *
 * Built with the activity: a result can only be asked for by what registers before it starts.
 */
class MediaPick(private val activity: FragmentActivity) {
    private var asked: MethodChannel.Result? = null
    private var maxBytes = Long.MAX_VALUE
    private var maxItems = MAX_ITEMS
    private val worker = Executors.newSingleThreadExecutor()

    private val picker = activity.registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()) { onPicked(picked(it)) }

    fun register(messenger: BinaryMessenger) {
        MethodChannel(messenger, "hollow/media_pick").setMethodCallHandler { call, result ->
            if (call.method != "pick") return@setMethodCallHandler result.notImplemented()
            if (asked != null) return@setMethodCallHandler result.error("busy", "A pick is open", null)
            maxBytes = call.argument<Number>("maxBytes")?.toLong() ?: Long.MAX_VALUE
            maxItems = (call.argument<Number>("maxItems")?.toInt() ?: MAX_ITEMS).coerceIn(1, MAX_ITEMS)
            asked = result
            try {
                picker.launch(request())
            } catch (e: ActivityNotFoundException) {
                asked = null
                result.error("no_picker", e.message, null)
            }
        }
    }

    /**
     * Pictures and videos, up to what the album still has room for; no type set, so both kinds
     * show. The system picker takes a maximum only above one; without it, it picks one.
     */
    private fun request(): Intent =
        if (hasSystemPicker()) {
            Intent(MediaStore.ACTION_PICK_IMAGES).apply {
                if (maxItems > 1) putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, maxItems)
            }
        } else {
            Intent(Intent.ACTION_OPEN_DOCUMENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                .setType("*/*")
                .putExtra(Intent.EXTRA_MIME_TYPES, arrayOf("image/*", "video/*"))
                .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, maxItems > 1)
        }

    private fun hasSystemPicker(): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU ||
            (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                SdkExtensions.getExtensionVersion(Build.VERSION_CODES.R) >= 2)

    private fun picked(answer: ActivityResult): List<Uri> {
        val data = answer.data?.takeIf { answer.resultCode == Activity.RESULT_OK } ?: return emptyList()
        val clips = data.clipData
        if (clips != null) return (0 until clips.itemCount).mapNotNull { clips.getItemAt(it).uri }.take(maxItems)
        return listOfNotNull(data.data)
    }

    /** A new process finds nobody waiting: nothing is copied. */
    private fun onPicked(uris: List<Uri>) {
        val waiting = asked ?: return
        asked = null
        if (uris.isEmpty()) return waiting.success(null)
        worker.execute {
            val dir = File(activity.cacheDir, "file_picker/${System.currentTimeMillis()}")
            val picked = uris.map { copy(it, dir) }
            activity.runOnUiThread { waiting.success(picked) }
        }
    }

    private fun copy(uri: Uri, dir: File): Map<String, Any?> {
        val resolver = activity.contentResolver
        var name: String? = null
        var size: Long? = null
        runCatching {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use {
                if (it.moveToFirst()) {
                    if (!it.isNull(0)) name = it.getString(0)
                    if (!it.isNull(1)) size = it.getLong(1)
                }
            }
        }
        val shown = plainName(name, resolver.getType(uri))
        val tooBig = mapOf("name" to shown, "size" to maxBytes + 1, "path" to null)
        if ((size ?: 0L) > maxBytes) return tooBig
        val target = runCatching { dir.mkdirs(); unused(dir, shown) }.getOrNull()
            ?: return failed(shown)
        return runCatching {
            val copied = resolver.openInputStream(uri)?.use { from ->
                target.outputStream().use { to -> copyAtMost(from, to, maxBytes) }
            } ?: return failed(shown)
            if (copied > maxBytes) {
                target.delete()
                tooBig
            } else {
                mapOf("name" to target.name, "size" to copied, "path" to target.path)
            }
        }.getOrElse {
            target.delete()
            failed(shown)
        }
    }

    private fun failed(name: String): Map<String, Any?> =
        mapOf("name" to name, "path" to null, "failed" to true)

    /** The provider's name as one plain file name, its extension from the type when it has none. */
    private fun plainName(raw: String?, type: String?): String {
        val base = raw.orEmpty().substringAfterLast('/').replace("\u0000", "").trim().trimStart('.')
            .ifEmpty { "picked" }
        if (base.contains('.')) return base
        val ext = type?.let { MimeTypeMap.getSingleton().getExtensionFromMimeType(it) } ?: return base
        return "$base.$ext"
    }

    private fun unused(dir: File, name: String): File {
        var file = File(dir, name)
        var n = 1
        while (file.exists()) file = File(dir, "${n++}_$name")
        return file
    }

    companion object {
        /** `kMaxAlbumItems`: one album takes ten. */
        private const val MAX_ITEMS = 10
    }
}

/**
 * Copies [from] into [to] and returns the bytes copied, stopping once more than [limit] came: the
 * answer is then over [limit] and [to] holds a cut copy.
 */
internal fun copyAtMost(from: InputStream, to: OutputStream, limit: Long): Long {
    val buffer = ByteArray(1 shl 16)
    var total = 0L
    while (total <= limit) {
        val n = from.read(buffer)
        if (n < 0) break
        to.write(buffer, 0, n)
        total += n
    }
    return total
}
