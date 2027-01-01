package com.waku.mobile

import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Fingerprint
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.waku.mobile.data.PendingDeepLink
import com.waku.mobile.platform.BiometricGate
import com.waku.mobile.platform.GatewayMonitorService
import com.waku.mobile.ui.AppViewModel
import com.waku.mobile.ui.WakuNavHost
import com.waku.mobile.ui.theme.WakuMobileTheme

class MainActivity : FragmentActivity() {

    private val viewModel: AppViewModel by viewModels()

    private var biometricUnlocked by mutableStateOf(false)
    private var biometricError by mutableStateOf<String?>(null)
    private var foreground by mutableStateOf(false)
    private var authenticating = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()

        handleIntent(intent)

        val app = application as WakuMobileApp
        setContent {
            val currentPrefs by viewModel.preferences.collectAsStateWithLifecycle()
            val failed by app.repository.storageFailed.collectAsStateWithLifecycle()
            val savedNavigation = rememberSaveableStateHolder()
            val locked = currentPrefs.biometricLockEnabled && !biometricUnlocked

            LaunchedEffect(currentPrefs.keepScreenOn) {
                if (currentPrefs.keepScreenOn) {
                    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                } else {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                }
            }

            LaunchedEffect(currentPrefs.biometricLockEnabled) {
                if (currentPrefs.biometricLockEnabled) {
                    window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                } else {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
                    biometricUnlocked = false
                }
            }

            LaunchedEffect(foreground, locked) {
                if (!foreground) return@LaunchedEffect
                if (locked) {
                    triggerBiometricUnlock()
                } else {
                    app.repository.loadGateways()
                    app.repository.resumeAttachedTerminals()
                    if (currentPrefs.monitorServiceEnabled) GatewayMonitorService.start(this@MainActivity)
                }
            }

            WakuMobileTheme(themeMode = currentPrefs.themeMode) {
                if (locked) {
                    BiometricLockScreen(
                        errorMessage = biometricError,
                        onRetry = { triggerBiometricUnlock() },
                    )
                } else if (failed) {
                    StorageRecoveryDialog { reset -> app.repository.loadGateways(reset) }
                } else {
                    savedNavigation.SaveableStateProvider("navigation") {
                        WakuNavHost(viewModel = viewModel)
                    }
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        foreground = true
    }

    override fun onPause() {
        foreground = false
        super.onPause()
    }

    override fun onStop() {
        biometricUnlocked = false
        super.onStop()
    }

    private fun handleIntent(intent: Intent?) {
        if (intent == null) return

        // 1. Deep-link from attention notification -> straight to (hostId, sessionId)
        val hostId = intent.getStringExtra(EXTRA_HOST_ID)
        val sessionId = intent.getStringExtra(EXTRA_SESSION_ID)
        if (!hostId.isNullOrBlank() && !sessionId.isNullOrBlank()) {
            viewModel.submitDeepLink(PendingDeepLink.OpenSession(hostId, sessionId))
            intent.removeExtra(EXTRA_HOST_ID)
            intent.removeExtra(EXTRA_SESSION_ID)
            return
        }

        // 2. Deep-link from QR pairing URI: narel-pair://v1?url=...&secret=...
        val dataUri = intent.data
        if (dataUri != null && dataUri.scheme == "narel-pair") {
            viewModel.submitDeepLink(PendingDeepLink.PairUri(dataUri.toString()))
            intent.data = null
        }
    }

    private fun triggerBiometricUnlock() {
        if (authenticating || !foreground) return
        authenticating = true
        biometricError = null
        BiometricGate.authenticate(
            activity = this,
            onSuccess = {
                authenticating = false
                biometricUnlocked = true
                biometricError = null
            },
            onError = { err ->
                authenticating = false
                biometricError = err
            },
        )
    }

    companion object {
        const val EXTRA_HOST_ID = "com.waku.mobile.EXTRA_HOST_ID"
        const val EXTRA_SESSION_ID = "com.waku.mobile.EXTRA_SESSION_ID"
    }
}

@Composable
private fun StorageRecoveryDialog(onRecover: (Boolean) -> Unit) {
    var confirm by remember { mutableStateOf(false) }
    AlertDialog(
        onDismissRequest = { confirm = false },
        title = { Text(if (confirm) "Forget all desktops?" else "Cannot read saved desktops") },
        text = {
            Text(if (confirm) "This removes all local credentials. You will need to pair again."
                 else "Unlock the device and retry. If the encryption key is unavailable, reset local pairing data.")
        },
        confirmButton = {
            Button(onClick = { onRecover(confirm) }) { Text(if (confirm) "Forget all" else "Retry") }
        },
        dismissButton = {
            TextButton(onClick = { confirm = !confirm }) { Text(if (confirm) "Cancel" else "Reset…") }
        },
    )
}

@Composable
private fun BiometricLockScreen(
    errorMessage: String?,
    onRetry: () -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxSize(),
        color = MaterialTheme.colorScheme.background,
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(32.dp),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(
                imageVector = Icons.Default.Fingerprint,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.primary,
                modifier = Modifier.size(64.dp),
            )
            Spacer(modifier = Modifier.height(16.dp))
            Text(
                text = "Narel Mobile Locked",
                style = MaterialTheme.typography.titleLarge,
            )
            Spacer(modifier = Modifier.height(8.dp))
            Text(
                text = errorMessage ?: "Authenticate to view your remote CLI conversations.",
                style = MaterialTheme.typography.bodyMedium,
                color = if (errorMessage != null) {
                    MaterialTheme.colorScheme.error
                } else {
                    MaterialTheme.colorScheme.onSurfaceVariant
                },
            )
            Spacer(modifier = Modifier.height(24.dp))
            Button(onClick = onRetry) {
                Text("Unlock")
            }
        }
    }
}
