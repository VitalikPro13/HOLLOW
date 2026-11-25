package com.anonlisten.hollow

import android.util.Log

/**
 * The hang-up Dart can no longer send: when MainActivity's engine goes with a DM call up, Rust
 * sends the call's end itself (`engine_gone.rs`), so the other side hears a hang-up rather than a
 * link that drops and ends at its watchdog.
 *
 * Dart names the call while it lives (`setHangUpTarget`); the ids stay in memory here, never in a
 * log or anything the OS sees.
 */
object EngineGone {
    private const val TAG = "HollowEngineGone"

    @JvmStatic
    private external fun nativeHangUp(peer: String, callId: String): Boolean

    /** Main thread. Never blocks: Rust only queues the end for its node. */
    fun hangUp(target: HangUpTarget?) {
        target ?: return
        try {
            // FRB opens the library from Dart; ART needs its own load to bind JNI.
            System.loadLibrary("hollow_core")
            if (!nativeHangUp(target.peer, target.callId)) Log.w(TAG, "hang-up not queued")
        } catch (t: Throwable) {
            Log.w(TAG, "hang-up unavailable: ${t.javaClass.simpleName}")
        }
    }
}

/** The live DM call Dart named: who to hang up on, and which call. */
data class HangUpTarget(val peer: String, val callId: String) {
    override fun toString() = "HangUpTarget"

    companion object {
        /** Null for anything but two non-empty ids (Dart clears the target with no arguments). */
        fun of(peer: String?, callId: String?): HangUpTarget? =
            if (peer.isNullOrEmpty() || callId.isNullOrEmpty()) null else HangUpTarget(peer, callId)
    }
}
