package com.anonlisten.hollow

import com.anonlisten.hollow.StorageKeepAliveRules.Path
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class StorageKeepAliveRulesTest {
    @Test
    fun android14AndLaterTakeTheJobOlderTheService() {
        assertEquals(Path.SERVICE, StorageKeepAliveRules.path(24))
        assertEquals(Path.SERVICE, StorageKeepAliveRules.path(33))
        assertEquals(Path.JOB, StorageKeepAliveRules.path(34))
        assertEquals(Path.JOB, StorageKeepAliveRules.path(37))
    }

    @Test
    fun theTextNamesTheFileAndItsPercent() {
        assertEquals("film.mkv, 42%", StorageKeepAliveRules.text("film.mkv", 42))
        assertEquals("film.mkv, 100%", StorageKeepAliveRules.text("film.mkv", 250))
        assertEquals("film.mkv, 0%", StorageKeepAliveRules.text("film.mkv", -3))
    }

    @Test
    fun aHiddenNameLeavesOnlyThePercent() {
        assertEquals("7%", StorageKeepAliveRules.text("", 7))
        assertEquals("7%", StorageKeepAliveRules.text("   ", 7))
    }

    @Test
    fun aStopRightAfterAStartWaitsForStartForeground() {
        assertEquals(2_000L, StorageKeepAliveRules.stopWaitMs(startedAt = 10_000L, now = 10_000L))
        assertEquals(500L, StorageKeepAliveRules.stopWaitMs(startedAt = 10_000L, now = 11_500L))
        assertEquals(0L, StorageKeepAliveRules.stopWaitMs(startedAt = 10_000L, now = 30_000L))
    }

    @Test
    fun aStoppedJobComesBackOnlyWhileDartStillHolds() {
        assertTrue(StorageKeepAliveRules.rescheduleOnStop(holding = true, cancelledByApp = false, stoppedByUser = false))
        assertFalse(StorageKeepAliveRules.rescheduleOnStop(holding = false, cancelledByApp = false, stoppedByUser = false))
        assertFalse(StorageKeepAliveRules.rescheduleOnStop(holding = true, cancelledByApp = true, stoppedByUser = false))
        assertFalse(StorageKeepAliveRules.rescheduleOnStop(holding = true, cancelledByApp = false, stoppedByUser = true))
    }
}
