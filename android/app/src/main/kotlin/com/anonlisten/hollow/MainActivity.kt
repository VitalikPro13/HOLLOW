package com.anonlisten.hollow

import android.app.ActivityManager
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.os.Process
import android.provider.Settings
import android.telephony.TelephonyManager
import android.view.WindowManager
import androidx.activity.OnBackPressedCallback
import io.flutter.embedding.android.FlutterFragmentActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.lang.ref.WeakReference

// FlutterFragmentActivity (not FlutterActivity): required by local_auth's
// BiometricPrompt integration.
class MainActivity : FlutterFragmentActivity() {
    private val CHANNEL = "com.anonlisten.hollow/platform"
    private val SECRET_CLIP_LABEL = "hollow-secret"
    private var relayNetworkWatch: RelayNetworkWatch? = null
    private val saveSheet = SaveSheet(this)
    private val mediaPick = MediaPick(this)
    private val distributorLink = DistributorLink(this)

    companion object {
        private val engines = EngineExit()

        /** The activity whose engine runs the node; another one only forwards to it. */
        private var owner: WeakReference<MainActivity>? = null

        /** An arrival that came while [owner] was finishing: started once the owner is gone. */
        private var waiting: Intent? = null

        // Long enough for the OS call's Telecom disconnect, which detach posts, to go out, and
        // with a hang-up queued, for Rust to seal and send it.
        private const val EXIT_DELAY_MS = 300L
        private const val EXIT_DELAY_HANG_UP_MS = 1_000L
    }

    /** A second instance that handed its intent to [owner]: no engine work, no exit. */
    private var forwarded = false

    /** This engine came after an earlier one in this process (EngineExit.created). */
    private var replacesEarlier = false

    /** The live DM call Dart named, hung up from Rust if this engine dies with it. */
    private var hangUp: HangUpTarget? = null

    private val rootBack = object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
            if (EngineExit.backMovesToBack(isTaskRoot)) {
                moveTaskToBack(true)
                return
            }
            isEnabled = false
            onBackPressedDispatcher.onBackPressed()
            isEnabled = true
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        val other = owner?.get()?.takeIf { it !== this && !it.isDestroyed }
        val arrival = EngineExit.arrival(ownerLive = other != null, ownerFinishing = other?.isFinishing == true)
        if (arrival != EngineExit.Arrival.RUN) {
            forwarded = true
            super.onCreate(savedInstanceState)
            if (arrival == EngineExit.Arrival.FORWARD) other?.takeForwarded(intent) else waiting = Intent(intent)
            // From onCreate straight to onDestroy: Flutter never runs Dart in this engine.
            finish()
            return
        }
        replacesEarlier = engines.created()
        owner = WeakReference(this)
        super.onCreate(savedInstanceState)
        // Added before FlutterFragment's own callback (added on its start), so Flutter pops its
        // routes first and this runs only once Flutter passes Back on.
        onBackPressedDispatcher.addCallback(rootBack)
    }

    private fun takeForwarded(link: Intent) {
        setIntent(link)
        onNewIntent(link)
        val tasks = (getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager)?.appTasks.orEmpty()
        tasks.firstOrNull {
            @Suppress("DEPRECATION")
            val id = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) it.taskInfo.taskId else it.taskInfo.id
            id == taskId
        }?.moveToFront()
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        // A forwarded instance's engine gets no plugins and takes no channel from the owner. Flutter
        // may still run its Dart (seen on API 37 with a cleared task): it asks its role and stops.
        if (forwarded) {
            MethodChannel(flutterEngine.dartExecutor.binaryMessenger, CHANNEL).setMethodCallHandler { call, result ->
                if (call.method == "engineRole") result.success(EngineExit.role(forwarded = true, replacesEarlier = false))
                else result.notImplemented()
            }
            return
        }
        super.configureFlutterEngine(flutterEngine)
        HollowHwKey.register()
        registerPrivacyChannel(flutterEngine)
        VideoPoster.register(flutterEngine.dartExecutor.binaryMessenger)
        saveSheet.register(flutterEngine.dartExecutor.binaryMessenger)
        mediaPick.register(flutterEngine.dartExecutor.binaryMessenger)
        distributorLink.register(flutterEngine.dartExecutor.binaryMessenger)
        HollowSfx.register(this, flutterEngine.dartExecutor.binaryMessenger)
        OsCallBridge.attach(this, flutterEngine.dartExecutor.binaryMessenger)

        val relayTriggers =
            MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "hollow/relay_triggers")
        relayNetworkWatch?.stop()
        relayNetworkWatch = RelayNetworkWatch(this) {
            relayTriggers.invokeMethod("network", null)
        }.also { it.start() }

        // Whether calls can start on an earpiece (#154): a tablet has none, so
        // Settings hides the speaker switch there.
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "hollow/audio_hardware")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "hasEarpiece" -> result.success(hasEarpiece())
                    else -> result.notImplemented()
                }
            }

        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "hollow/link_keep_alive")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "start" -> { LinkKeepAliveService.start(this); result.success(null) }
                    "stop" -> { LinkKeepAliveService.stop(this); result.success(null) }
                    else -> result.notImplemented()
                }
            }

        StorageKeepAlive.register(this, flutterEngine)

        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, CHANNEL)
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "getSdkInt" -> {
                        result.success(Build.VERSION.SDK_INT)
                    }
                    // The node an earlier engine of this process left is stopped before this
                    // engine starts its own (node_provider.dart).
                    "engineRole" -> {
                        result.success(EngineExit.role(forwarded = false, replacesEarlier = replacesEarlier))
                    }
                    "setHangUpTarget" -> {
                        hangUp = HangUpTarget.of(call.argument<String>("peer"), call.argument<String>("callId"))
                        result.success(null)
                    }
                    // Which store (if any) installed this APK. Google Play
                    // reports com.android.vending; a sideload reports null.
                    // The shop UI is hidden entirely on store builds.
                    "getInstallerPackage" -> {
                        val installer = try {
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                                packageManager.getInstallSourceInfo(packageName)
                                    .installingPackageName
                            } else {
                                @Suppress("DEPRECATION")
                                packageManager.getInstallerPackageName(packageName)
                            }
                        } catch (e: Exception) {
                            null
                        }
                        result.success(installer)
                    }
                    // Per-app notification settings exist from O; older
                    // releases only have the app details page.
                    "openNotificationSettings" -> {
                        val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                                .putExtra(Settings.EXTRA_APP_PACKAGE, packageName)
                        } else {
                            Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
                                .setData(Uri.parse("package:$packageName"))
                        }
                        val opened = try {
                            startActivity(intent)
                            true
                        } catch (e: Exception) {
                            false
                        }
                        result.success(opened)
                    }
                    // Settings > Get help's starting country: the mobile network the
                    // phone is on now, then the SIM's. Neither read needs a permission.
                    "getTelephonyCountries" -> {
                        val tm = getSystemService(Context.TELEPHONY_SERVICE) as? TelephonyManager
                        result.success(mapOf(
                            "network" to try { tm?.networkCountryIso } catch (e: Exception) { null },
                            "sim" to try { tm?.simCountryIso } catch (e: Exception) { null },
                        ))
                    }
                    // The clock warning's button (clock_skew_banner.dart).
                    "openDateSettings" -> {
                        val opened = try {
                            startActivity(Intent(Settings.ACTION_DATE_SETTINGS))
                            true
                        } catch (e: Exception) {
                            false
                        }
                        result.success(opened)
                    }
                    else -> result.notImplemented()
                }
            }
    }

    private fun hasEarpiece(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.M) {
            return packageManager.hasSystemFeature(PackageManager.FEATURE_TELEPHONY)
        }
        val audio = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        return audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
            .any { it.type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE }
    }

    // Phrase screens, the App Lock and secrets on the clipboard
    // (privacy_screen.dart, secret_clipboard.dart).
    private fun registerPrivacyChannel(flutterEngine: FlutterEngine) {
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "hollow/privacy")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    // Only while a phrase screen is up: screenshots stay allowed
                    // everywhere else.
                    "setSecureScreen" -> {
                        if (call.arguments == true) {
                            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                        } else {
                            window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
                        }
                        result.success(null)
                    }
                    // App Lock on: recents keeps no picture of the last screen.
                    "setSwitcherCover" -> {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                            setRecentsScreenshotEnabled(call.arguments != true)
                        }
                        result.success(null)
                    }
                    "copySecret" -> {
                        val clip = ClipData.newPlainText(
                            SECRET_CLIP_LABEL, call.argument<String>("text") ?: "")
                        // Keyboards and the clipboard preview then show dots.
                        val sensitiveKey = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                            ClipDescription.EXTRA_IS_SENSITIVE
                        } else {
                            "android.content.extra.IS_SENSITIVE"
                        }
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                            clip.description.extras = PersistableBundle().apply {
                                putBoolean(sensitiveKey, true)
                            }
                        }
                        clipboard().setPrimaryClip(clip)
                        result.success(true)
                    }
                    // Judged by our clip's label, never its text. A window without
                    // focus cannot see the clipboard, so Dart asks again on resume.
                    "clearSecret" -> {
                        if (!hasWindowFocus()) {
                            result.success("unknown")
                        } else if (clipboard().primaryClipDescription?.label?.toString() == SECRET_CLIP_LABEL) {
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                                clipboard().clearPrimaryClip()
                            } else {
                                clipboard().setPrimaryClip(ClipData.newPlainText("", ""))
                            }
                            result.success("cleared")
                        } else {
                            result.success("other")
                        }
                    }
                    else -> result.notImplemented()
                }
            }
    }

    private fun clipboard(): ClipboardManager =
        getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager

    // N7: a call's microphone foreground type can only be taken in the foreground, so it is
    // added when the app comes back; the mic permission dialog pauses us and closing it resumes
    // us, so this is also the permission-result callback whichever plugin asked.
    override fun onResume() {
        super.onResume()
        OsCallBridge.onForeground()
    }

    override fun onDestroy() {
        if (forwarded) {
            super.onDestroy()
            return
        }
        // Dart goes with the engine: the call it held is hung up from Rust, then the OS call ends.
        // Only the node's owner speaks: OsCallBridge is one per process.
        val current = owner?.get()
        val target = hangUp
        hangUp = null
        if (EngineExit.speaksForTheNode(isOwner = current === this, ownerEmpty = current == null)) {
            EngineGone.hangUp(target)
            OsCallBridge.detach()
        }
        relayNetworkWatch?.stop()
        relayNetworkWatch = null
        super.onDestroy()
        if (current === this) owner = null
        val next = waiting
        waiting = null
        if (next != null) {
            try {
                applicationContext.startActivity(next.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            } catch (e: Exception) {
                // The person opens Hollow again: the exit below still runs.
            }
        }
        // The engine is gone and the node can serve no other: end the process as Android does for
        // a task swiped away with no foreground service (EngineExit).
        if (engines.destroyed(isChangingConfigurations, arrivalWaiting = next != null)) {
            Handler(Looper.getMainLooper()).postDelayed({
                if (engines.stillEmpty()) Process.killProcess(Process.myPid())
            }, if (target != null) EXIT_DELAY_HANG_UP_MS else EXIT_DELAY_MS)
        }
    }
}
