package com.anonlisten.hollow

/**
 * The rules behind the storage node upload hold (`StorageKeepAlive.kt`), free of Android imports
 * so JVM tests pin them.
 */
object StorageKeepAliveRules {
    enum class Path {
        /** A user-initiated data transfer job: Android 14 and later. */
        JOB,

        /** A dataSync foreground service: below 14, where user-initiated jobs do not exist. */
        SERVICE,
    }

    /** Android 14 (UPSIDE_DOWN_CAKE), the first with user-initiated jobs. */
    const val JOB_MIN_SDK = 34

    /** How long a stop waits after a start, so the service has called startForeground. */
    const val STOP_AFTER_START_MS = 2_000L

    fun path(sdk: Int): Path = if (sdk >= JOB_MIN_SDK) Path.JOB else Path.SERVICE

    fun percent(raw: Int): Int = raw.coerceIn(0, 100)

    /** "{file}, {percent}%"; just the percent when the name may not show. */
    fun text(name: String, percent: Int): String {
        val p = percent(percent)
        val shown = name.trim()
        return if (shown.isEmpty()) "$p%" else "$shown, $p%"
    }

    fun stopWaitMs(startedAt: Long, now: Long): Long =
        (startedAt + STOP_AFTER_START_MS - now).coerceAtLeast(0L)

    /**
     * Whether a job the system stopped runs again later. Only while Dart still holds, and never
     * after the app cancelled it or the person stopped it: a rescheduled job in a process whose
     * upload already ended would hold a notification for nothing.
     */
    fun rescheduleOnStop(holding: Boolean, cancelledByApp: Boolean, stoppedByUser: Boolean): Boolean =
        holding && !cancelledByApp && !stoppedByUser
}
