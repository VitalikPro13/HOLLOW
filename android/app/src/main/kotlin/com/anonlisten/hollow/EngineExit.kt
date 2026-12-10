package com.anonlisten.hollow

/**
 * The rules that keep one Flutter engine per process in front of the Rust node. Flutter destroys
 * MainActivity's engine with the activity, but the node lives in Rust statics: a process kept past
 * it (a call's foreground service still up when the task is swiped away) held a node no screen
 * could use, stayed online so no push woke it, and the next engine was refused with
 * "Node is already running" (Nov 24-25).
 *
 * - The last activity destroyed for good ends the process ([destroyed], [stillEmpty]).
 * - An engine that comes after an earlier one in the same process (a launch inside the exit
 *   delay, a recreation) stops the node the earlier one left and starts its own ([created]).
 * - A second activity while one lives (a link opened from another app's task) hands its intent
 *   to the live one and finishes; while the live one is finishing it waits and starts after it
 *   ([arrival]), so two engines never run at once.
 * - Back at the task root moves the task back instead of finishing ([backMovesToBack]).
 *
 * Main thread only, like the activity callbacks that drive it.
 */
class EngineExit {
    private var live = 0
    private var engines = 0

    /**
     * Counts an admitted activity. True when an earlier activity's engine came before it in this
     * process: its node, if it started one, belongs to no live screen now.
     */
    fun created(): Boolean {
        live++
        engines++
        return engines > 1
    }

    /**
     * True when the last activity went for good: the caller ends the process. An arrival that
     * waited for this one ([Arrival.AFTER_OWNER]) is starting, so it keeps the process.
     */
    fun destroyed(changingConfigurations: Boolean, arrivalWaiting: Boolean = false): Boolean {
        if (live > 0) live--
        return live == 0 && !changingConfigurations && !arrivalWaiting
    }

    /** Asked again just before the exit: an activity created meanwhile keeps the process. */
    fun stillEmpty(): Boolean = live == 0

    enum class Arrival {
        /** No owner lives: this activity's engine runs the node. */
        RUN,

        /** The owner lives: it takes this intent, and this activity finishes. */
        FORWARD,

        /** The owner is finishing: this intent starts again once the owner is gone. */
        AFTER_OWNER,
    }

    companion object {
        /** Never two engines at once: the old isolate still drains the node's events. */
        fun arrival(ownerLive: Boolean, ownerFinishing: Boolean): Arrival = when {
            !ownerLive -> Arrival.RUN
            ownerFinishing -> Arrival.AFTER_OWNER
            else -> Arrival.FORWARD
        }

        /**
         * Whether an activity's end hangs up and detaches the OS call bridge (one per process):
         * only the owner's, or any while no owner is known.
         */
        fun speaksForTheNode(isOwner: Boolean, ownerEmpty: Boolean): Boolean = isOwner || ownerEmpty

        /**
         * What Dart learns first (`settleEarlierEngine`): "forwarded" stops its launch at once,
         * "replaces" settles the earlier engine's node before the boot gates, "first" goes on.
         */
        fun role(forwarded: Boolean, replacesEarlier: Boolean): String = when {
            forwarded -> "forwarded"
            replacesEarlier -> "replaces"
            else -> "first"
        }

        /**
         * Android 11 and older finish the root activity on Back (12+ move the task back): that
         * ended a call running in the background, so the root moves back on every version.
         */
        fun backMovesToBack(isTaskRoot: Boolean): Boolean = isTaskRoot
    }
}
