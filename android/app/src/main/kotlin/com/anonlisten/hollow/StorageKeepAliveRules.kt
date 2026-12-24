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

    /** What asks for the job or service. */
    enum class Ask { START, UPDATE, FOREGROUND }

    fun path(sdk: Int): Path = if (sdk >= JOB_MIN_SDK) Path.JOB else Path.SERVICE

    fun percent(raw: Int): Int = raw.coerceIn(0, 100)

    /** "{file}, {percent}%"; just the percent when the name may not show. */
    fun text(name: String, percent: Int): String {
        val p = percent(percent)
        val shown = name.trim()
        return if (shown.isEmpty()) "$p%" else "$shown, $p%"
    }

    /** The notification title; a neutral one while names may not show (App Lock, HOL-SEC-155). */
    fun title(hidden: Boolean, preparing: Boolean): String = when {
        hidden -> "Hollow"
        preparing -> "Preparing to send"
        else -> "Copying to your storage node"
    }

    /**
     * Whether to ask for the job or service now. Never after the wipe or while one is up. A
     * start asks; a progress update or a resume asks only while Hollow is on screen and nothing
     * is asked yet: an ask refused in the background (Android 12+ services, every user-initiated
     * job) is not asked again per update, but one refused while starting up on screen is.
     */
    fun mayAsk(on: Ask, holding: Boolean, wiped: Boolean, up: Boolean, asked: Boolean, visible: Boolean): Boolean =
        when (on) {
            Ask.START -> !wiped && !up
            Ask.UPDATE, Ask.FOREGROUND -> visible && holding && !wiped && !up && !asked
        }

    /**
     * Whether a stop may end the service from outside now: only once it called startForeground,
     * else Android kills the app. One still starting ends itself when it sees nothing held.
     */
    fun stopServiceNow(foregroundStarted: Boolean): Boolean = foregroundStarted

    /** The upload bytes a job scheduled at [base] bytes sent expects, from the hold's total. */
    fun estimate(total: Long, base: Long): Long = (total - base).coerceAtLeast(0L)

    /** The upload bytes a job scheduled at [base] bytes sent has moved. */
    fun transferred(sent: Long, base: Long): Long = (sent - base).coerceAtLeast(0L)

    /**
     * Whether a job the system stopped runs again later. Only while Dart still holds, and never
     * after the app cancelled it or the person stopped it: a rescheduled job in a process whose
     * upload already ended would hold a notification for nothing.
     */
    fun rescheduleOnStop(holding: Boolean, cancelledByApp: Boolean, stoppedByUser: Boolean): Boolean =
        holding && !cancelledByApp && !stoppedByUser
}
