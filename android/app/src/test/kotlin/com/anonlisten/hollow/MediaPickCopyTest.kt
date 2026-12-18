package com.anonlisten.hollow

import java.io.ByteArrayOutputStream
import java.io.InputStream
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class MediaPickCopyTest {
    /** A provider that never ends, as one whose SIZE says nothing or lies. */
    private class Endless : InputStream() {
        var served = 0L
        override fun read(): Int = 0.also { served++ }
        override fun read(b: ByteArray, off: Int, len: Int): Int = len.also { served += len }
    }

    // Review R2-4: the cap held only when the provider reported a SIZE.
    @Test
    fun aCopyStopsPastTheCapWhateverTheProviderSaid() {
        val limit = 300_000L
        val from = Endless()
        val to = ByteArrayOutputStream()
        val copied = copyAtMost(from, to, limit)
        assertTrue("over the cap, so Dart refuses it", copied > limit)
        assertTrue("never much past the cap", from.served <= limit + (1 shl 16))
        assertEquals(copied, to.size().toLong())
    }

    @Test
    fun aFileUnderTheCapCopiesWhole() {
        val bytes = ByteArray(70_000) { it.toByte() }
        val to = ByteArrayOutputStream()
        assertEquals(70_000L, copyAtMost(bytes.inputStream(), to, 70_000L))
        assertTrue(bytes.contentEquals(to.toByteArray()))
    }
}
