package com.anonlisten.hollow

import com.anonlisten.hollow.StorageKeepAliveRules.Ask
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
    fun aServiceIsStoppedFromOutsideOnlyAfterItsStartForeground() {
        assertTrue(StorageKeepAliveRules.stopServiceNow(foregroundStarted = true))
        assertFalse(StorageKeepAliveRules.stopServiceNow(foregroundStarted = false))
    }

    @Test
    fun aProgressUpdateInTheBackgroundNeverAsksAgain() {
        for (asked in listOf(true, false)) {
            assertFalse(StorageKeepAliveRules.mayAsk(Ask.UPDATE, holding = true, wiped = false, up = false, asked = asked, visible = false))
        }
    }

    @Test
    fun anAskRefusedOnScreenIsAskedAgainOnTheNextUpdate() {
        assertTrue(StorageKeepAliveRules.mayAsk(Ask.UPDATE, holding = true, wiped = false, up = false, asked = false, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.UPDATE, holding = true, wiped = false, up = false, asked = true, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.UPDATE, holding = true, wiped = false, up = true, asked = false, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.UPDATE, holding = true, wiped = true, up = false, asked = false, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.UPDATE, holding = false, wiped = false, up = false, asked = false, visible = true))
    }

    @Test
    fun aStartAsksUnlessUpOrWiped() {
        for (visible in listOf(true, false)) {
            assertTrue(StorageKeepAliveRules.mayAsk(Ask.START, holding = true, wiped = false, up = false, asked = false, visible = visible))
            assertTrue(StorageKeepAliveRules.mayAsk(Ask.START, holding = true, wiped = false, up = false, asked = true, visible = visible))
            assertFalse(StorageKeepAliveRules.mayAsk(Ask.START, holding = true, wiped = false, up = true, asked = true, visible = visible))
            assertFalse(StorageKeepAliveRules.mayAsk(Ask.START, holding = true, wiped = true, up = false, asked = false, visible = visible))
        }
    }

    @Test
    fun aResumeAsksOnlyForAHoldWithNothingAskedOrUp() {
        assertTrue(StorageKeepAliveRules.mayAsk(Ask.FOREGROUND, holding = true, wiped = false, up = false, asked = false, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.FOREGROUND, holding = false, wiped = false, up = false, asked = false, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.FOREGROUND, holding = true, wiped = false, up = false, asked = true, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.FOREGROUND, holding = true, wiped = false, up = true, asked = false, visible = true))
        assertFalse(StorageKeepAliveRules.mayAsk(Ask.FOREGROUND, holding = true, wiped = true, up = false, asked = false, visible = true))
    }

    @Test
    fun theJobIsSizedByWhatIsLeftAndReportsWhatItMoved() {
        assertEquals(700L, StorageKeepAliveRules.estimate(total = 1_000L, base = 300L))
        assertEquals(0L, StorageKeepAliveRules.estimate(total = 300L, base = 400L))
        assertEquals(250L, StorageKeepAliveRules.transferred(sent = 550L, base = 300L))
        assertEquals(0L, StorageKeepAliveRules.transferred(sent = 100L, base = 300L))
    }

    @Test
    fun underAppLockTheTitleIsNeutral() {
        assertEquals("Hollow", StorageKeepAliveRules.title(hidden = true, preparing = false))
        assertEquals("Hollow", StorageKeepAliveRules.title(hidden = true, preparing = true))
    }

    @Test
    fun theTitleSaysCopyingOnlyWhileBytesGoToTheNode() {
        assertEquals("Copying to your storage node", StorageKeepAliveRules.title(hidden = false, preparing = false))
        assertEquals("Preparing to send", StorageKeepAliveRules.title(hidden = false, preparing = true))
    }

    @Test
    fun aStoppedJobComesBackOnlyWhileDartStillHolds() {
        assertTrue(StorageKeepAliveRules.rescheduleOnStop(holding = true, cancelledByApp = false, stoppedByUser = false))
        assertFalse(StorageKeepAliveRules.rescheduleOnStop(holding = false, cancelledByApp = false, stoppedByUser = false))
        assertFalse(StorageKeepAliveRules.rescheduleOnStop(holding = true, cancelledByApp = true, stoppedByUser = false))
        assertFalse(StorageKeepAliveRules.rescheduleOnStop(holding = true, cancelledByApp = false, stoppedByUser = true))
    }
}
