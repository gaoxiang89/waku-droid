package com.waku.mobile

import android.app.Application
import com.waku.mobile.data.InputDroppedException
import com.waku.mobile.data.TerminalInputQueue
import java.util.Collections
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.waku_mobile_core.MobileClient
import uniffi.waku_mobile_core.NoHandle

@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class TerminalInputQueueTest {
    /** Each write blocks, like a gateway round trip, until [replies] has a permit. */
    private class Gateway : MobileClient(NoHandle) {
        val replies = Semaphore(0)
        val writes: MutableList<String> = Collections.synchronizedList(mutableListOf())

        @Volatile
        var failing = false

        private fun accept(text: String) {
            writes.add(text)
            check(replies.tryAcquire(10, TimeUnit.SECONDS))
            check(!failing) { "offline" }
        }

        override fun writeTerminal(hostId: String, sessionId: String, runtimeId: String, data: ByteArray) =
            accept(data.decodeToString())

        override fun sendComposerMessage(
            hostId: String, sessionId: String, runtimeId: String, text: String, bracketedPaste: Boolean,
        ) = accept("<$text>")
    }

    private fun withQueue(block: suspend TestScope.(Gateway, TerminalInputQueue) -> Unit) = runTest {
        Dispatchers.setMain(UnconfinedTestDispatcher(testScheduler))
        try {
            block(Gateway(), TerminalInputQueue(backgroundScope))
        } finally {
            Dispatchers.resetMain()
        }
    }

    private fun TestScope.type(
        queue: TerminalInputQueue, gateway: Gateway, vararg keys: String,
    ): List<Deferred<Result<Unit>>> = keys.map { key ->
        async(Dispatchers.Main.immediate) {
            queue.write(gateway, "local", "session", "runtime", key.toByteArray())
        }
    }

    @Test
    fun keysTypedDuringARoundTripStayOrderedAndShareAWrite() = withQueue { gateway, queue ->
        val first = type(queue, gateway, "g", "i", "t")
        val message = async(Dispatchers.Main.immediate) {
            queue.sendMessage(gateway, "local", "session", "runtime", "hello", true)
        }
        val rest = type(queue, gateway, "a", "\u001b", "b", "c")
        gateway.replies.release(10)
        assertTrue((first + message + rest).awaitAll().all { it.isSuccess })
        // A message stays separate, and ESC is never joined with the next key.
        assertEquals(listOf("g", "it", "<hello>", "a\u001b", "bc"), gateway.writes.toList())
    }

    @Test
    fun aFailedWriteDropsQueuedInputInsteadOfReplayingIt() = withQueue { gateway, queue ->
        gateway.failing = true
        val typed = type(queue, gateway, "r", "m", " ", "x")
        gateway.replies.release()
        val results = typed.awaitAll()
        assertEquals("offline", results.first().exceptionOrNull()?.message)
        assertTrue(results.drop(1).all { it.exceptionOrNull() is InputDroppedException })

        gateway.failing = false
        gateway.replies.release()
        assertTrue(type(queue, gateway, "ok").awaitAll().single().isSuccess)
        assertEquals(listOf("r", "ok"), gateway.writes.toList())
    }
}
