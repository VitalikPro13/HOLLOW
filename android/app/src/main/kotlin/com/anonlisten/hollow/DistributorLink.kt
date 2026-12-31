package com.anonlisten.hollow

import android.content.Intent
import android.net.Uri
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.fragment.app.FragmentActivity
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/**
 * Puts the UnifiedPush service the person just picked on screen for a moment
 * (unified_push_service.dart). Android lets an app start its listener only right after it was
 * there, and UnifiedPush gives every service a link activity that draws nothing. The intent
 * names the package and carries nothing else; its answer is not read.
 */
class DistributorLink(private val activity: FragmentActivity) {
    private val asks = LinkAsks()

    fun register(messenger: BinaryMessenger) {
        MethodChannel(messenger, "hollow/distributor").setMethodCallHandler { call, result ->
            when (call.method) {
                "link" -> link(call.arguments as String, result)
                "open" -> result.success(open(call.arguments as String))
                else -> result.notImplemented()
            }
        }
    }

    private fun link(distributor: String, result: MethodChannel.Result) {
        val ask = asks.next { result.success(it) }
        lateinit var launcher: ActivityResultLauncher<Intent>
        // A launcher of its own each time: one shared by all would hand a late result to
        // whoever asked last.
        launcher = activity.activityResultRegistry.register(
            "hollow-distributor-${ask.number}", ActivityResultContracts.StartActivityForResult()) {
            launcher.unregister()
            ask.answer(true)
        }
        try {
            launcher.launch(Intent(Intent.ACTION_VIEW, Uri.parse("unifiedpush://link"))
                .setPackage(distributor))
        } catch (e: RuntimeException) {
            // None in this service, or not open to other apps.
            launcher.unregister()
            ask.answer(false)
        }
    }

    private fun open(distributor: String): Boolean {
        val app = activity.packageManager.getLaunchIntentForPackage(distributor) ?: return false
        return try {
            activity.startActivity(app)
            true
        } catch (e: RuntimeException) {
            false
        }
    }
}

/** The link activities asked for, one at a time: the next one ends an open one unlinked. */
internal class LinkAsks {
    private var last: Ask? = null

    fun next(tell: (Boolean) -> Unit): Ask {
        last?.answer(false)
        return Ask((last?.number ?: 0) + 1, tell).also { last = it }
    }

    /** Told once; a result that comes after that is nobody's. */
    class Ask(val number: Int, private var tell: ((Boolean) -> Unit)?) {
        fun answer(linked: Boolean) {
            val waiting = tell ?: return
            tell = null
            waiting(linked)
        }
    }
}
