package com.anonlisten.hollow

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class EngineExitTest {
    // Nov 24 (Pixel): swiped away during a DM call, the call service kept the process and its
    // node, and the relaunched app showed "Node is already running" with no connection.
    @Test
    fun theLastActivityGoingForGoodEndsTheProcess() {
        val exit = EngineExit()
        exit.created()
        assertTrue(exit.destroyed(changingConfigurations = false))
        assertTrue(exit.stillEmpty())
    }

    @Test
    fun aRecreationForAConfigurationChangeKeepsTheProcess() {
        val exit = EngineExit()
        exit.created()
        assertFalse(exit.destroyed(changingConfigurations = true))
    }

    // A replacement created before the old activity's destroy (a relaunch racing a finish).
    @Test
    fun anotherLiveActivityKeepsTheProcess() {
        val exit = EngineExit()
        exit.created()
        exit.created()
        assertFalse(exit.destroyed(changingConfigurations = false))
        assertFalse(exit.stillEmpty())
        assertTrue(exit.destroyed(changingConfigurations = false))
    }

    // The exit waits a beat for the hang-up and the OS call's teardown; a launch inside it keeps
    // the process, and that launch's engine takes the node over.
    @Test
    fun anActivityCreatedBeforeTheExitRunsCancelsItAndTakesTheNodeOver() {
        val exit = EngineExit()
        assertFalse(exit.created())
        assertTrue(exit.destroyed(changingConfigurations = false))
        assertTrue(exit.created())
        assertFalse(exit.stillEmpty())
    }

    @Test
    fun aRecreatedActivityTakesTheNodeOver() {
        val exit = EngineExit()
        assertFalse(exit.created())
        assertFalse(exit.destroyed(changingConfigurations = true))
        assertTrue(exit.created())
    }

    @Test
    fun theFirstEngineOfAProcessTakesNothingOver() {
        assertFalse(EngineExit().created())
    }

    @Test
    fun anUnmatchedDestroyNeverCountsBelowZero() {
        val exit = EngineExit()
        assertTrue(exit.destroyed(changingConfigurations = false))
        exit.created()
        assertFalse(exit.stillEmpty())
    }

    // A hollow:// link opened from another app's task without NEW_TASK makes a second
    // MainActivity: it must never run a second engine beside the live one, finishing or not (the
    // old isolate still drains the node's events and its end detaches the one OS call bridge).
    @Test
    fun aSecondActivityRunsOnlyWhenNoOwnerLives() {
        assertEquals(EngineExit.Arrival.RUN, EngineExit.arrival(ownerLive = false, ownerFinishing = false))
        assertEquals(EngineExit.Arrival.FORWARD, EngineExit.arrival(ownerLive = true, ownerFinishing = false))
        assertEquals(EngineExit.Arrival.AFTER_OWNER, EngineExit.arrival(ownerLive = true, ownerFinishing = true))
    }

    // The arrival that waited is started from the owner's onDestroy: the process must stay.
    @Test
    fun anArrivalWaitingForTheOwnerKeepsTheProcess() {
        val exit = EngineExit()
        exit.created()
        assertFalse(exit.destroyed(changingConfigurations = false, arrivalWaiting = true))
        assertTrue(exit.stillEmpty())
    }

    @Test
    fun onlyTheOwnersEndHangsUpAndDetachesTheBridge() {
        assertTrue(EngineExit.speaksForTheNode(isOwner = true, ownerEmpty = false))
        assertFalse(EngineExit.speaksForTheNode(isOwner = false, ownerEmpty = false))
        assertTrue(EngineExit.speaksForTheNode(isOwner = false, ownerEmpty = true))
    }

    // A forwarded instance's Dart did run (API 37, cleared task) and started the boot gates and a
    // node beside the owner's: it must learn it is forwarded before anything else.
    @Test
    fun theRoleDartLearnsFirst() {
        assertEquals("forwarded", EngineExit.role(forwarded = true, replacesEarlier = true))
        assertEquals("forwarded", EngineExit.role(forwarded = true, replacesEarlier = false))
        assertEquals("replaces", EngineExit.role(forwarded = false, replacesEarlier = true))
        assertEquals("first", EngineExit.role(forwarded = false, replacesEarlier = false))
    }

    @Test
    fun backAtTheTaskRootMovesTheTaskBackElsewhereItFinishes() {
        assertTrue(EngineExit.backMovesToBack(isTaskRoot = true))
        assertFalse(EngineExit.backMovesToBack(isTaskRoot = false))
    }
}
