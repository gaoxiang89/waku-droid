package com.waku.mobile

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.hardware.biometrics.BiometricManager
import android.net.Uri
import androidx.core.content.FileProvider
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.ViewModelProvider
import androidx.test.core.app.ApplicationProvider
import com.waku.mobile.data.GatewayStorage
import com.waku.mobile.data.PendingDeepLink
import com.waku.mobile.platform.BiometricGate
import com.waku.mobile.platform.GatewayMonitorService
import com.waku.mobile.ui.AppViewModel
import java.io.ByteArrayOutputStream
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadow.api.Shadow
import org.robolectric.shadows.ShadowBiometricManager
import org.xmlpull.v1.XmlPullParser

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = WakuMobileApp::class)
class LifecycleTest {
    @Test
    fun incomingLinksAreConsumedWithoutPersistingSecretsInTheIntent() {
        val app = ApplicationProvider.getApplicationContext<WakuMobileApp>()
        app.repository.updatePreferences { it.copy(biometricLockEnabled = true) }
        val uri = "narel-pair://v1?url=https%3A%2F%2Fdesktop.example.org&secret=test"
        val activity = Robolectric.buildActivity(
            MainActivity::class.java, Intent(Intent.ACTION_VIEW, Uri.parse(uri)),
        ).create()
        val vm = ViewModelProvider(activity.get())[AppViewModel::class.java]
        assertEquals(PendingDeepLink.PairUri(uri), vm.pendingDeepLink.value)
        assertEquals(null, activity.get().intent.data)
        val attention = Intent().putExtra(MainActivity.EXTRA_HOST_ID, "local")
            .putExtra(MainActivity.EXTRA_SESSION_ID, "session")
        activity.newIntent(attention)
        assertEquals(PendingDeepLink.OpenSession("local", "session"), vm.pendingDeepLink.value)
        assertFalse(activity.get().intent.hasExtra(MainActivity.EXTRA_SESSION_ID))
        activity.destroy()
    }

    @Test
    fun unavailableBiometricsNeverUnlock() {
        val activity = Robolectric.buildActivity(FragmentActivity::class.java).setup()
        val manager = activity.get().getSystemService(BiometricManager::class.java)!!
        Shadow.extract<ShadowBiometricManager>(manager).setCanAuthenticate(false)
        var error = false
        BiometricGate.authenticate(
            activity.get(),
            onSuccess = { throw AssertionError("Unlocked without authentication") },
            onError = { error = true },
        )
        assertTrue(error)
        activity.destroy()
    }

    @Test
    fun cameraProviderExposesOnlyThePhotoCache() {
        val app = ApplicationProvider.getApplicationContext<WakuMobileApp>()
        val authority = "${app.packageName}.photos"
        val info = requireNotNull(app.packageManager.resolveContentProvider(authority, PackageManager.GET_META_DATA))
        assertFalse(info.exported)
        assertTrue(info.grantUriPermissions)
        val roots = mutableListOf<Pair<String, String?>>()
        app.resources.getXml(info.metaData.getInt("android.support.FILE_PROVIDER_PATHS")).use { parser ->
            while (parser.next() != XmlPullParser.END_DOCUMENT) {
                if (parser.eventType == XmlPullParser.START_TAG && parser.name != "paths") {
                    roots.add(parser.name to parser.getAttributeValue(null, "path"))
                }
            }
        }
        assertEquals(listOf("cache-path" to "camera/"), roots)
        // FileProvider compares canonical paths using Android's '/' separator.
        if (File.separatorChar == '/') {
            fun uri(relative: String) = FileProvider.getUriForFile(app, authority, File(app.cacheDir, relative))
            assertThrows(IllegalArgumentException::class.java) { uri("private") }
            assertEquals("content://$authority/photos/image.png", uri("camera/image.png").toString())
        }
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun largePhotoIsReopenedAndSubsampled() {
        val app = ApplicationProvider.getApplicationContext<WakuMobileApp>()
        val uri = Uri.parse("content://gallery/photo")
        val bitmap = Bitmap.createBitmap(4096, 256, Bitmap.Config.ARGB_8888)
        val photo = ByteArrayOutputStream()
        assertTrue(bitmap.compress(Bitmap.CompressFormat.PNG, 100, photo))
        val data = photo.toByteArray().copyOf(4 * 1024 * 1024 + 1)
        bitmap.recycle()
        shadowOf(app.contentResolver).registerInputStreamSupplier(uri) { data.inputStream() }
        val (name, bytes) = AppViewModel(app).readAndCompressAttachment(app.contentResolver, uri)
        assertTrue(name.endsWith(".jpg"))
        val jpeg = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
        assertEquals(2048, jpeg.width)
        assertEquals(128, jpeg.height)
        jpeg.recycle()
    }

    @Test
    fun notificationStopPersistsAcrossServiceRecreation() {
        val app = ApplicationProvider.getApplicationContext<WakuMobileApp>()
        app.repository.updatePreferences { it.copy(monitorServiceEnabled = true) }
        val service = Robolectric.buildService(GatewayMonitorService::class.java).create()
        service.get().onStartCommand(Intent("com.waku.mobile.action.STOP_MONITOR"), 0, 1)
        service.destroy()
        assertFalse(app.repository.preferences.value.monitorServiceEnabled)
        assertFalse(GatewayStorage(app).loadPreferences().monitorServiceEnabled)
    }

    @Test
    fun timeoutAlsoDisablesAutoRestart() {
        val app = ApplicationProvider.getApplicationContext<WakuMobileApp>()
        app.repository.updatePreferences { it.copy(monitorServiceEnabled = true) }
        val service = Robolectric.buildService(GatewayMonitorService::class.java).create()
        service.get().onTimeout(1, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        service.destroy()
        assertFalse(GatewayStorage(app).loadPreferences().monitorServiceEnabled)
    }

    @Test
    fun unreadableCredentialsAreNotTreatedAsAnEmptyWritableStore() {
        val app = ApplicationProvider.getApplicationContext<WakuMobileApp>()
        val prefs = app.getSharedPreferences("waku_mobile_secure_store", Context.MODE_PRIVATE)
        val name = "paired_gateways_aes_gcm"
        prefs.edit().putString(name, "AA==").apply()
        val store = GatewayStorage(app)
        assertThrows(IllegalStateException::class.java) { store.loadGateways() }
        assertThrows(IllegalStateException::class.java) { store.setActiveGateway("desktop") }
        assertEquals("AA==", prefs.getString(name, null))
    }
}
