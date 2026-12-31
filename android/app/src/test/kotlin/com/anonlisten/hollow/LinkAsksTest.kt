package com.anonlisten.hollow

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Test

class LinkAsksTest {
    private val told = mutableListOf<String>()
    private fun LinkAsks.ask(name: String) = next { told.add("$name $it") }

    @Test
    fun aLateResultAnswersNoNewerLink() {
        val asks = LinkAsks()
        val first = asks.ask("ntfy")
        val second = asks.ask("Sunup")
        assertEquals("the next pick ends the open one", listOf("ntfy false"), told)
        first.answer(true)
        assertEquals(listOf("ntfy false"), told)
        second.answer(true)
        assertEquals(listOf("ntfy false", "Sunup true"), told)
    }

    @Test
    fun eachLinkIsAnsweredOnce() {
        val asks = LinkAsks()
        val first = asks.ask("ntfy")
        first.answer(true)
        first.answer(false)
        val second = asks.ask("ntfy")
        assertEquals(listOf("ntfy true"), told)
        assertNotEquals("a launcher's name is never used twice", first.number, second.number)
    }
}
