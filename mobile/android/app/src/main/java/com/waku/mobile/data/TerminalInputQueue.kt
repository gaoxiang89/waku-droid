package com.waku.mobile.data

import androidx.annotation.MainThread
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.waku_mobile_core.MobileClient

/** Input queued behind a write that failed. It is never sent later. */
internal class InputDroppedException : Exception("Earlier input was not delivered")

/**
 * Sends terminal input one write at a time, in the order it was submitted.
 *
 * Each write waits for a gateway round trip, so keystrokes typed meanwhile are
 * joined into the next one. State is confined to the main thread.
 */
internal class TerminalInputQueue(private val scope: CoroutineScope) {
    private data class Target(
        val client: MobileClient,
        val hostId: String,
        val sessionId: String,
        val runtimeId: String,
    )

    /** [bytes] is null for a [message], which must stay a write of its own. */
    private class Entry(
        val target: Target,
        val bytes: ByteArray?,
        val message: (() -> Unit)?,
    ) {
        val done = CompletableDeferred<Result<Unit>>()
    }

    private val pending = ArrayDeque<Entry>()
    private var draining = false

    @MainThread
    suspend fun write(
        client: MobileClient,
        hostId: String,
        sessionId: String,
        runtimeId: String,
        bytes: ByteArray,
    ) = submit(Entry(Target(client, hostId, sessionId, runtimeId), bytes, null))

    @MainThread
    suspend fun sendMessage(
        client: MobileClient,
        hostId: String,
        sessionId: String,
        runtimeId: String,
        text: String,
        bracketedPaste: Boolean,
    ) = submit(
        Entry(Target(client, hostId, sessionId, runtimeId), null) {
            client.sendComposerMessage(hostId, sessionId, runtimeId, text, bracketedPaste)
        },
    )

    private suspend fun submit(entry: Entry): Result<Unit> {
        // Enqueue before the first suspension: callers rely on call order.
        pending.addLast(entry)
        if (!draining) {
            draining = true
            scope.launch(Dispatchers.Main.immediate) { drain() }
        }
        return entry.done.await()
    }

    private suspend fun drain() {
        while (pending.isNotEmpty()) {
            val batch = nextBatch()
            val first = batch.first()
            val result = runCatching {
                withContext(Dispatchers.IO) { first.message?.invoke() ?: first.target.write(batch) }
            }
            first.done.complete(result)
            val dropped = Result.failure<Unit>(InputDroppedException())
            batch.drop(1).forEach { it.done.complete(if (result.isSuccess) result else dropped) }
            if (result.isFailure) {
                // The connection may be back already. Replaying a tail without
                // its beginning could run a different command.
                val stale = pending.filter { it.target.client === first.target.client }
                pending.removeAll(stale)
                stale.forEach { it.done.complete(dropped) }
            }
        }
        draining = false
    }

    private fun nextBatch(): List<Entry> {
        val batch = mutableListOf(pending.removeFirst())
        var size = batch[0].bytes?.size ?: return batch
        while (true) {
            val next = pending.firstOrNull() ?: break
            val bytes = next.bytes ?: break
            // ESC joined with the next key would read as Alt+key.
            if (batch.last().bytes.contentEquals(ESC)) break
            if (next.target != batch[0].target || size + bytes.size > MAX_WRITE_BYTES) break
            size += bytes.size
            batch.add(pending.removeFirst())
        }
        return batch
    }

    private fun Target.write(batch: List<Entry>) {
        val joined = ByteArrayOutputStream()
        batch.forEach { entry -> entry.bytes?.let { joined.write(it, 0, it.size) } }
        client.writeTerminal(hostId, sessionId, runtimeId, joined.toByteArray())
    }

    private companion object {
        const val MAX_WRITE_BYTES = 64 * 1024
        val ESC = byteArrayOf(0x1B)
    }
}
