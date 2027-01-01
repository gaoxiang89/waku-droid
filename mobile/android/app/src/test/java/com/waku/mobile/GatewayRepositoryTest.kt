package com.waku.mobile

import android.app.Application
import androidx.test.core.app.ApplicationProvider
import com.waku.mobile.data.AppPreferences
import com.waku.mobile.data.GatewayRepository
import com.waku.mobile.data.GatewayStorage
import com.waku.mobile.data.PairedGateway
import com.waku.mobile.data.TerminalDisplayMode
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.waku_mobile_core.MobileClient
import uniffi.waku_mobile_core.MobileEventListener
import uniffi.waku_mobile_core.MobileResizeController
import uniffi.waku_mobile_core.MobileStagedAttachment
import uniffi.waku_mobile_core.MobileTerminalSnapshot
import uniffi.waku_mobile_core.NoHandle

@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class GatewayRepositoryTest {
    private class Desktop(val events: MobileEventListener) : MobileClient(NoHandle) {
        val uploading = CompletableDeferred<Unit>()
        val finish = CountDownLatch(1)
        val takeovers = mutableListOf<Boolean>()
        override fun connect() = Unit
        override fun disconnect() = Unit

        override fun attachTerminal(
            hostId: String, sessionId: String, runtimeId: String, after: ULong?,
        ): MobileTerminalSnapshot {
            val snapshot = MobileTerminalSnapshot(
                hostId, sessionId, runtimeId, 5uL, true, 80u, 24u, false,
                MobileResizeController.UNCONTROLLED, "first".toByteArray(),
            )
            events.onTerminalSnapshot(snapshot)
            events.onTerminalOutput(hostId, sessionId, runtimeId, 10uL, " live".toByteArray())
            return snapshot
        }

        override fun resizeTerminal(
            hostId: String, sessionId: String, runtimeId: String, cols: UShort, rows: UShort, takeover: Boolean,
        ) {
            takeovers.add(takeover)
        }

        override fun stageTerminalAttachment(
            hostId: String, fileName: String, data: ByteArray,
        ): MobileStagedAttachment {
            uploading.complete(Unit)
            check(finish.await(10, TimeUnit.SECONDS))
            return MobileStagedAttachment("batch", true, "/old/photo.jpg", data.size.toULong())
        }
    }

    @Test
    fun automaticFitYieldsToDesktopUntilTheUserChoosesFit() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        try {
            val app = ApplicationProvider.getApplicationContext<Application>()
            val storage = GatewayStorage(app)
            storage.savePreferences(AppPreferences(biometricLockEnabled = true))
            lateinit var desktop: Desktop
            val repo = GatewayRepository(app, storage) { _, events -> Desktop(events).also { desktop = it } }
            val gateway = PairedGateway("pc", "https://pc.example.org", "id", "test", "pc", "FULL", active = true)
            repo.activateGateways(listOf(gateway))
            repo.attachToSession("local", "session", "runtime").getOrThrow()
            testScheduler.runCurrent()
            repo.resizeActiveTerminal(50, 20, fit = true).getOrThrow()
            assertEquals(listOf(false), desktop.takeovers)
            assertEquals(80, repo.terminalBridge.emulator.mColumns)
            desktop.events.onTerminalResized("local", "session", 100u, 32u, MobileResizeController.DESKTOP)
            testScheduler.runCurrent()
            assertEquals(TerminalDisplayMode.FOLLOW_DESKTOP, repo.activeTerminal.value!!.displayMode)
            repo.setDisplayMode(TerminalDisplayMode.MOBILE_FIT)
            repo.resizeActiveTerminal(50, 20, fit = true).getOrThrow()
            assertEquals(listOf(false, true), desktop.takeovers)
            assertEquals(100 to 32, repo.activeTerminal.value!!.beforeFit)
        } finally {
            Dispatchers.resetMain()
        }
    }

    @Test
    fun snapshotIsAppliedOnceAndOldGatewayCannotWriteToNewSession() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val app = ApplicationProvider.getApplicationContext<Application>()
        val storage = GatewayStorage(app)
        storage.savePreferences(AppPreferences(biometricLockEnabled = true))
        val clients = mutableListOf<Desktop>()
        val repo = GatewayRepository(app, storage) { _, events -> Desktop(events).also(clients::add) }
        suspend fun attach(id: String) {
            val gateway = PairedGateway(id, "https://$id.example.org", id, "test", id, "FULL", active = true)
            repo.activateGateways(listOf(gateway))
            val before = repo.terminalBridge.revision.value
            repo.attachToSession("local", "session", "runtime").getOrThrow()
            testScheduler.runCurrent()
            assertEquals(before + 3, repo.terminalBridge.revision.value)
            assertEquals("first live", repo.terminalBridge.emulator.screen.transcriptText)
            assertFalse(repo.activeTerminal.value!!.attaching)
        }
        try {
            attach("one")
            val old = clients.single()
            val upload = async {
                repo.stageAttachmentIntoComposer("local", "session", "photo.jpg", byteArrayOf(1))
            }
            old.uploading.await()
            assertTrue(repo.activeTerminal.value!!.uploadingAttachment)
            attach("two")
            assertTrue(old.uniffiIsDestroyed)
            old.events.onTerminalOutput("local", "session", "runtime", 14uL, " old".toByteArray())
            old.events.onTerminalExited("local", "session", "runtime")
            old.finish.countDown()
            assertTrue(upload.await().isFailure)
            testScheduler.runCurrent()
            assertEquals("first live", repo.terminalBridge.emulator.screen.transcriptText)
            assertFalse(repo.activeTerminal.value!!.exited)
            assertTrue(repo.composerDrafts.value.isEmpty())
        } finally {
            clients.forEach { it.finish.countDown() }
            Dispatchers.resetMain()
        }
    }
}
