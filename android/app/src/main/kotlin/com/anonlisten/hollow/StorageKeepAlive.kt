package com.anonlisten.hollow

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import com.anonlisten.hollow.StorageKeepAliveRules.Path
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel

/**
 * Holds the process while a storage node upload runs with Hollow in the background
 * (lib/src/core/services/storage_keep_alive.dart): Android 14 and later through a user-initiated
 * data transfer job, older releases through a dataSync foreground service. The upload itself
 * runs in Rust; this only keeps the process from being frozen or killed and shows its progress.
 *
 * Ends when Dart says the last upload ended, when the app is wiped (Dart's signal, which also
 * refuses every later start in the process) and when the engine that drives it goes (a swipe
 * from recents ends the process right after, EngineExit). A Task Manager stop is told to Dart.
 * Uploads go over any network, mobile data included.
 *
 * Main thread only: the channel, the lifecycle, the job and service callbacks all run there.
 */
object StorageKeepAlive {
    private const val TAG = "HollowStorageKeepAlive"
    private const val CHANNEL = "hollow/storage_keep_alive"
    private const val NOTIFICATION_CHANNEL_ID = "hollow_storage_upload"
    internal const val NOTIFICATION_ID = 7342
    private const val JOB_ID = 7342

    /** Dart holds: at least one node-only upload or large pass runs. */
    internal var holding = false
        private set

    /** The app was wiped: nothing holds again in this process. */
    private var wiped = false
    private var name = ""
    private var percent = 0

    /** A large send is still being prepared: nothing goes to the node yet. */
    private var preparing = false

    /** App Lock or an unknown protection state: a neutral title and no name (HOL-SEC-155). */
    private var hidden = true

    /** The hold's network bytes as Dart counts them, and where the running job's count began. */
    private var sent = 0L
    private var total = 0L
    private var jobBase = 0L
    private var jobEstimate = 0L

    /** The job or service is asked for or up; an ask refused in the background waits for the next start or resume. */
    private var asked = false
    private var job: JobService? = null
    private var jobParams: JobParameters? = null
    internal var service: Service? = null
    private var dart: MethodChannel? = null

    /** The activity is resumed (on screen). */
    private var visible = false

    private val path get() = StorageKeepAliveRules.path(Build.VERSION.SDK_INT)
    private val up get() = job != null || service != null

    fun register(activity: Activity, engine: FlutterEngine) {
        val app = activity.applicationContext
        val channel = MethodChannel(engine.dartExecutor.binaryMessenger, CHANNEL)
        dart = channel
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "start" -> {
                    start(app, call)
                    result.success(null)
                }
                "update" -> {
                    update(app, call)
                    result.success(null)
                }
                "stop" -> {
                    stop(app)
                    result.success(null)
                }
                "wipe" -> {
                    wipe(app)
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }
        // Dart goes with its engine and can no longer say stop.
        engine.addEngineLifecycleListener(object : FlutterEngine.EngineLifecycleListener {
            override fun onPreEngineRestart() = stop(app)
            override fun onEngineWillDestroy() {
                if (dart === channel) dart = null
                stop(app)
            }
        })
        // A start refused in the background is asked again once Hollow is back on screen.
        (activity as? LifecycleOwner)?.lifecycle?.addObserver(LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> {
                    visible = true
                    onForeground(app)
                }
                Lifecycle.Event.ON_PAUSE, Lifecycle.Event.ON_DESTROY -> visible = false
                else -> {}
            }
        })
    }

    private fun take(call: MethodCall) {
        name = call.argument<String>("name") ?: ""
        percent = StorageKeepAliveRules.percent(call.argument<Int>("percent") ?: 0)
        preparing = call.argument<Boolean>("preparing") ?: false
        hidden = call.argument<Boolean>("hidden") ?: true
        sent = (call.argument<Number>("sent") ?: 0).toLong().coerceAtLeast(0L)
        total = (call.argument<Number>("total") ?: 0).toLong().coerceAtLeast(0L)
    }

    private fun start(context: Context, call: MethodCall) {
        if (wiped) return
        holding = true
        take(call)
        if (up) post(context)
        if (StorageKeepAliveRules.mayAsk(StorageKeepAliveRules.Ask.START, holding, wiped, up, asked, visible)) ask(context)
    }

    private fun update(context: Context, call: MethodCall) {
        if (wiped || !holding) return
        take(call)
        if (up) {
            post(context)
        } else if (StorageKeepAliveRules.mayAsk(StorageKeepAliveRules.Ask.UPDATE, holding, wiped, up, asked, visible)) {
            ask(context)
        }
    }

    private fun onForeground(context: Context) {
        if (StorageKeepAliveRules.mayAsk(StorageKeepAliveRules.Ask.FOREGROUND, holding, wiped, up, asked, visible)) ask(context)
    }

    private fun stop(context: Context) {
        holding = false
        asked = false
        name = ""
        // The cancel ends it: a start before its onStopJob schedules a new job.
        job = null
        jobParams = null
        when (path) {
            Path.JOB -> try {
                context.getSystemService(JobScheduler::class.java)?.cancel(JOB_ID)
            } catch (e: Exception) {
                Log.w(TAG, "cancel failed: ${e.javaClass.simpleName}")
            }
            // Only a service that called startForeground may be stopped from outside (else the
            // app is killed); one still starting stops itself in serviceStarted.
            Path.SERVICE -> if (StorageKeepAliveRules.stopServiceNow(service != null)) {
                context.stopService(Intent(context, StorageKeepAliveService::class.java))
            }
        }
    }

    /** The wipe: ends the hold at once and refuses every later start in this process. */
    private fun wipe(context: Context) {
        wiped = true
        hidden = true
        stop(context)
        try {
            context.getSystemService(NotificationManager::class.java)?.cancel(NOTIFICATION_ID)
        } catch (e: Exception) {
            Log.w(TAG, "cancel notification failed: ${e.javaClass.simpleName}")
        }
    }

    private fun ask(context: Context) {
        asked = when (path) {
            Path.JOB -> scheduleJob(context)
            Path.SERVICE -> try {
                ContextCompat.startForegroundService(context, Intent(context, StorageKeepAliveService::class.java))
                true
            } catch (e: Exception) {
                // From the background (Android 12+): the upload goes on while the process lives.
                Log.w(TAG, "service refused: ${e.javaClass.simpleName}")
                false
            }
        }
    }

    // Only while Hollow is on screen (or in a state that may start an activity); a refusal
    // returns RESULT_FAILURE and the next start or resume asks again.
    private fun scheduleJob(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return false
        return try {
            jobBase = sent
            jobEstimate = StorageKeepAliveRules.estimate(total, jobBase)
            val builder = JobInfo.Builder(JOB_ID, ComponentName(context, StorageKeepAliveJob::class.java))
                .setUserInitiated(true)
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
            // The system sizes how long the job may run by the transfer it expects.
            if (jobEstimate > 0) builder.setEstimatedNetworkBytes(0L, jobEstimate)
            val ok = context.getSystemService(JobScheduler::class.java)?.schedule(builder.build()) == JobScheduler.RESULT_SUCCESS
            if (!ok) Log.w(TAG, "job refused")
            ok
        } catch (e: Exception) {
            Log.w(TAG, "job refused: ${e.javaClass.simpleName}")
            false
        }
    }

    /** A job the system started. False = nothing holds any more (a process the job restarted). */
    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    internal fun jobStarted(service: JobService, params: JobParameters): Boolean {
        if (!holding || wiped) return false
        job = service
        jobParams = params
        Log.i(TAG, "job holding")
        post(service)
        return true
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    internal fun jobStopped(params: JobParameters): Boolean {
        // A run stop() already let go of, arriving after a newer start (one service object
        // serves every run, so the run is told apart by its parameters).
        val current = jobParams === params
        if (current) {
            job = null
            jobParams = null
        }
        val byUser = params.stopReason == JobParameters.STOP_REASON_USER
        val again = StorageKeepAliveRules.rescheduleOnStop(
            holding,
            cancelledByApp = params.stopReason == JobParameters.STOP_REASON_CANCELLED_BY_APP,
            stoppedByUser = byUser,
        )
        if (current) asked = again
        Log.i(TAG, "job stopped (${params.stopReason}), again=$again")
        if (byUser && holding) {
            // Dart learns it, so the uploads stopped here stay off and a new one holds again.
            holding = false
            asked = false
            name = ""
            try {
                dart?.invokeMethod("stoppedByUser", null)
            } catch (e: Exception) {
                Log.w(TAG, "stop not told: ${e.javaClass.simpleName}")
            }
        }
        return again
    }

    internal fun serviceStarted(service: Service) {
        this.service = service
        try {
            ServiceCompat.startForeground(
                service, NOTIFICATION_ID, notification(service),
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC else 0,
            )
        } catch (e: Exception) {
            Log.w(TAG, "foreground refused: ${e.javaClass.simpleName}")
            this.service = null
            asked = false
            service.stopSelf()
            return
        }
        // A stop (or the wipe) that came before this start: the service was still owed its
        // startForeground, so it ends itself now.
        if (!holding) {
            this.service = null
            service.stopSelf()
        } else {
            Log.i(TAG, "service holding")
        }
    }

    internal fun serviceGone(service: Service) {
        if (this.service === service) this.service = null
    }

    // The service ran out of time (Android 15's dataSync limit; this path is below 14, so a guard).
    internal fun serviceTimedOut(service: Service) {
        holding = false
        asked = false
        name = ""
        service.stopSelf()
    }

    private fun post(context: Context) {
        val n = notification(context)
        try {
            val j = job
            val p = jobParams
            if (j != null && p != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                j.setNotification(p, NOTIFICATION_ID, n, JobService.JOB_END_NOTIFICATION_POLICY_REMOVE)
                report(j, p)
            } else if (service != null) {
                // Without the notification permission this shows nothing; the service still runs.
                context.getSystemService(NotificationManager::class.java)?.notify(NOTIFICATION_ID, n)
            }
        } catch (e: Exception) {
            Log.w(TAG, "notification refused: ${e.javaClass.simpleName}")
        }
    }

    // The bytes this job moved, and its estimate once an upload joined or ended early.
    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun report(j: JobService, p: JobParameters) {
        try {
            val estimate = StorageKeepAliveRules.estimate(total, jobBase)
            if (estimate != jobEstimate && estimate > 0) {
                j.updateEstimatedNetworkBytes(p, 0L, estimate)
                jobEstimate = estimate
            }
            j.updateTransferredNetworkBytes(p, 0L, StorageKeepAliveRules.transferred(sent, jobBase))
        } catch (e: Exception) {
            Log.w(TAG, "bytes not reported: ${e.javaClass.simpleName}")
        }
    }

    private fun notification(context: Context): Notification {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.getSystemService(NotificationManager::class.java)?.createNotificationChannel(
                NotificationChannel(NOTIFICATION_CHANNEL_ID, "Storage node uploads", NotificationManager.IMPORTANCE_LOW))
        }
        val title = StorageKeepAliveRules.title(hidden, preparing)
        val text = StorageKeepAliveRules.text(if (hidden) "" else name, percent)
        // The lock screen shows the title and the bar, never the file name.
        val public = NotificationCompat.Builder(context, NOTIFICATION_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_hollow)
            .setContentTitle(title)
            .setProgress(100, percent, false)
            .build()
        val builder = NotificationCompat.Builder(context, NOTIFICATION_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_hollow)
            .setContentTitle(title)
            .setContentText(text)
            .setProgress(100, percent, false)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(public)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
        context.packageManager.getLaunchIntentForPackage(context.packageName)?.let {
            builder.setContentIntent(PendingIntent.getActivity(
                context, 0, it, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
        }
        return builder.build()
    }
}

/** Android 14 and later: the user-initiated data transfer job that holds the process. */
@RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
class StorageKeepAliveJob : JobService() {
    override fun onStartJob(params: JobParameters): Boolean = StorageKeepAlive.jobStarted(this, params)

    override fun onStopJob(params: JobParameters): Boolean = StorageKeepAlive.jobStopped(params)

    // The upload follows the network in Rust; the default only logs a warning on every change.
    override fun onNetworkChanged(params: JobParameters) {}
}

/** Below Android 14: the dataSync foreground service that holds the process. */
class StorageKeepAliveService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        StorageKeepAlive.serviceStarted(this)
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        StorageKeepAlive.serviceGone(this)
        super.onDestroy()
    }

    override fun onTimeout(startId: Int) = StorageKeepAlive.serviceTimedOut(this)

    override fun onTimeout(startId: Int, fgsType: Int) = StorageKeepAlive.serviceTimedOut(this)
}
