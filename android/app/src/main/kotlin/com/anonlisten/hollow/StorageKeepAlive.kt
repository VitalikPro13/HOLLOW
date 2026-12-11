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
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.anonlisten.hollow.StorageKeepAliveRules.Path
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

/**
 * Holds the process while a storage node upload runs with Hollow in the background
 * (lib/src/core/services/storage_keep_alive.dart): Android 14 and later through a user-initiated
 * data transfer job, older releases through a dataSync foreground service. The upload itself
 * runs in Rust; this only keeps the process from being frozen or killed and shows its progress.
 *
 * Ends when Dart says the last upload ended, when the app is wiped (Dart's signal) and when the
 * engine that drives it goes (a swipe from recents ends the process right after, EngineExit).
 * Uploads go over any network, mobile data included.
 *
 * Main thread only: the channel, the job and service callbacks and the delayed stop all run there.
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
    private var name = ""
    private var percent = 0

    /** The job or service is asked for or up; a failed ask is tried again on the next update. */
    private var asked = false
    private var job: JobService? = null
    private var jobParams: JobParameters? = null
    internal var service: Service? = null

    // Every start bumps it, so a delayed stop never ends a newer hold.
    private var generation = 0
    private var startedAt = 0L

    private val path get() = StorageKeepAliveRules.path(Build.VERSION.SDK_INT)

    fun register(activity: Activity, engine: FlutterEngine) {
        val app = activity.applicationContext
        MethodChannel(engine.dartExecutor.binaryMessenger, CHANNEL).setMethodCallHandler { call, result ->
            when (call.method) {
                "start" -> {
                    start(app, call.argument<String>("name") ?: "", call.argument<Int>("percent") ?: 0)
                    result.success(null)
                }
                "update" -> {
                    update(app, call.argument<String>("name") ?: "", call.argument<Int>("percent") ?: 0)
                    result.success(null)
                }
                "stop" -> {
                    stop(app)
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }
        // Dart goes with its engine and can no longer say stop.
        engine.addEngineLifecycleListener(object : FlutterEngine.EngineLifecycleListener {
            override fun onPreEngineRestart() = stop(app)
            override fun onEngineWillDestroy() = stop(app)
        })
    }

    private fun start(context: Context, fileName: String, pct: Int) {
        holding = true
        name = fileName
        percent = StorageKeepAliveRules.percent(pct)
        generation++
        startedAt = SystemClock.elapsedRealtime()
        if (job != null || service != null) post(context) else ask(context)
    }

    private fun update(context: Context, fileName: String, pct: Int) {
        if (!holding) return
        name = fileName
        percent = StorageKeepAliveRules.percent(pct)
        if (job != null || service != null) post(context) else if (!asked) ask(context)
    }

    private fun stop(context: Context) {
        holding = false
        asked = false
        // The cancel ends it: a start before its onStopJob schedules a new job.
        job = null
        jobParams = null
        when (path) {
            Path.JOB -> try {
                context.getSystemService(JobScheduler::class.java)?.cancel(JOB_ID)
            } catch (e: Exception) {
                Log.w(TAG, "cancel failed: ${e.javaClass.simpleName}")
            }
            Path.SERVICE -> {
                // A stop that reaches the service before its startForeground crashes the app.
                val mine = generation
                val wait = StorageKeepAliveRules.stopWaitMs(startedAt, SystemClock.elapsedRealtime())
                Handler(Looper.getMainLooper()).postDelayed({
                    if (generation == mine && !holding) {
                        context.stopService(Intent(context, StorageKeepAliveService::class.java))
                    }
                }, wait)
            }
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
    // returns RESULT_FAILURE and the next update asks again.
    private fun scheduleJob(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return false
        return try {
            val info = JobInfo.Builder(JOB_ID, ComponentName(context, StorageKeepAliveJob::class.java))
                .setUserInitiated(true)
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                .build()
            val ok = context.getSystemService(JobScheduler::class.java)?.schedule(info) == JobScheduler.RESULT_SUCCESS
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
        if (!holding) return false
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
        val again = StorageKeepAliveRules.rescheduleOnStop(
            holding,
            cancelledByApp = params.stopReason == JobParameters.STOP_REASON_CANCELLED_BY_APP,
            stoppedByUser = params.stopReason == JobParameters.STOP_REASON_USER,
        )
        if (params.stopReason == JobParameters.STOP_REASON_USER) holding = false
        if (current) asked = again
        Log.i(TAG, "job stopped (${params.stopReason}), again=$again")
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
        // A stop that came before this start: the service was still owed its startForeground.
        if (!holding) service.stopSelf() else Log.i(TAG, "service holding")
    }

    internal fun serviceGone(service: Service) {
        if (this.service === service) this.service = null
    }

    // The service ran out of time (Android 15's dataSync limit; this path is below 14, so a guard).
    internal fun serviceTimedOut(service: Service) {
        holding = false
        asked = false
        service.stopSelf()
    }

    private fun post(context: Context) {
        val n = notification(context)
        try {
            val j = job
            val p = jobParams
            if (j != null && p != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                j.setNotification(p, NOTIFICATION_ID, n, JobService.JOB_END_NOTIFICATION_POLICY_REMOVE)
            } else if (service != null) {
                // Without the notification permission this shows nothing; the service still runs.
                context.getSystemService(NotificationManager::class.java)?.notify(NOTIFICATION_ID, n)
            }
        } catch (e: Exception) {
            Log.w(TAG, "notification refused: ${e.javaClass.simpleName}")
        }
    }

    private fun notification(context: Context): Notification {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.getSystemService(NotificationManager::class.java)?.createNotificationChannel(
                NotificationChannel(NOTIFICATION_CHANNEL_ID, "Storage node uploads", NotificationManager.IMPORTANCE_LOW))
        }
        val title = "Copying to your storage node"
        // The lock screen shows the title and the bar, never the file name.
        val public = NotificationCompat.Builder(context, NOTIFICATION_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_hollow)
            .setContentTitle(title)
            .setProgress(100, percent, false)
            .build()
        val builder = NotificationCompat.Builder(context, NOTIFICATION_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_hollow)
            .setContentTitle(title)
            .setContentText(StorageKeepAliveRules.text(name, percent))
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
