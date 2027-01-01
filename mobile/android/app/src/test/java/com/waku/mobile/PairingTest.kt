package com.waku.mobile

import android.app.Application
import androidx.camera.core.ImageProxy
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import com.google.zxing.BarcodeFormat
import com.google.zxing.MultiFormatReader
import com.google.zxing.qrcode.QRCodeWriter
import com.waku.mobile.data.AppThemeMode
import com.waku.mobile.ui.screens.QrScannerScreen
import com.waku.mobile.ui.screens.decodeQrFromImageProxy
import com.waku.mobile.ui.theme.WakuMobileTheme
import java.lang.reflect.Proxy
import java.nio.ByteBuffer
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class PairingTest {
    @get:Rule val compose = createComposeRule()

    private var submissions = 0
    private var cancellations = 0

    private fun openPairing() {
        compose.setContent {
            WakuMobileTheme(themeMode = AppThemeMode.DARK) {
                QrScannerScreen(
                    pendingGatewayUrl = "https://desktop.example.org",
                    isPairing = false,
                    errorMessage = null,
                    onPreviewUri = { error("Unexpected scan") },
                    onConfirmPairing = { submissions++ },
                    onPairManual = { _, _, _ -> error("Unexpected manual submission") },
                    onClearError = { cancellations++ },
                    onBack = {},
                )
            }
        }
        compose.onNodeWithText("https://desktop.example.org").assertIsDisplayed()
        assertEquals(0, submissions)
    }

    @Test
    fun openingAndCancellingNeverSubmits() {
        openPairing()
        compose.onNodeWithText("Cancel").performClick()
        compose.waitForIdle()
        assertEquals(1, cancellations)
        assertEquals(0, submissions)
    }

    @Test
    fun paddedCameraFrameIsDecodedAndReleasedEvenOnFailure() {
        val text = "narel-pair://v1?url=https%3A%2F%2Fdesktop.example.org&secret=test"
        val qr = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 256, 256)
        val stride = qr.width + 16
        val data = ByteArray(stride * (qr.height - 1) + qr.width) { -1 }
        for (y in 0 until qr.height) for (x in 0 until qr.width) {
            if (qr[x, y]) data[y * stride + x] = 0
        }
        val plane = object : ImageProxy.PlaneProxy {
            override fun getBuffer(): ByteBuffer = ByteBuffer.wrap(data)
            override fun getRowStride() = stride
            override fun getPixelStride() = 1
        }
        var closed = 0
        val type = ImageProxy::class.java
        val frame = Proxy.newProxyInstance(type.classLoader, arrayOf(type)) { _, method, _ ->
            when (method.name) {
                "getWidth" -> qr.width
                "getHeight" -> qr.height
                "getPlanes" -> arrayOf(plane)
                "close" -> closed++
                else -> error(method.name)
            }
        } as ImageProxy
        val reader = MultiFormatReader()
        assertEquals(text, decodeQrFromImageProxy(frame, reader))
        assertEquals(1, closed)
        data.fill(-1)
        assertEquals(null, decodeQrFromImageProxy(frame, reader))
        assertEquals(2, closed)
    }

    @Test
    fun onlyConfirmationSubmits() {
        openPairing()
        compose.onNodeWithText("Pair").performClick()
        compose.waitForIdle()
        assertEquals(1, submissions)
    }
}
