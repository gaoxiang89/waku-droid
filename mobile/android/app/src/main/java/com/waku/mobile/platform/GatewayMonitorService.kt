package com.waku.mobile.platform

import android.Manifest
import android.app.Notification
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.waku.mobile.MainActivity
import com.waku.mobile.WakuMobileApp
import com.waku.mobile.data.AttentionNotificationEvent
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.MobileAttentionKind

/**
 * Optional Foreground Service keeping the gateway WebSocket connection alive in background
 * monitor mode and posting clickable notifications when a CLI session raises `SessionAttention`.
 *
 * Tapping an attention notification deep-links straight to `(hostId, sessionId)` in [MainActivity].
 */
class GatewayMonitorService : Service() {

    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var statusJob: Job? = null
    private var attentionJob: Job? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = application as WakuMobileApp
        val repo = app.repository
        if (intent?.action == ACTION_STOP || !repo.preferences.value.monitorServiceEnabled) {
            stopMonitoring()
            return START_NOT_STICKY
        }

        val initialNotification = buildMonitorNotification(
            gatewayLabel = repo.activeGateway.value?.displayHost ?: "No gateway",
            state = repo.connectionState.value,
        )

        val fgsType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
        } else {
            0
        }
        ServiceCompat.startForeground(this, MONITOR_NOTIFICATION_ID, initialNotification, fgsType)

        if (statusJob == null) {
            statusJob = serviceScope.launch {
                repo.connectionState.collect { state ->
                    val label = repo.activeGateway.value?.displayHost ?: "Gateway"
                    updateMonitorNotification(label, state)
                }
            }
        }

        if (attentionJob == null) {
            attentionJob = serviceScope.launch {
                repo.attentionEvents.collect { event ->
                    postAttentionNotification(event)
                }
            }
        }

        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        stopMonitoring()
    }

    private fun stopMonitoring() {
        (application as WakuMobileApp).repository.updatePreferences {
            it.copy(monitorServiceEnabled = false)
        }
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        statusJob?.cancel()
        attentionJob?.cancel()
        serviceScope.cancel()
        super.onDestroy()
    }

    private fun updateMonitorNotification(gatewayLabel: String, state: ConnectionState) {
        postNotification(MONITOR_NOTIFICATION_ID, buildMonitorNotification(gatewayLabel, state))
    }

    private fun buildMonitorNotification(
        gatewayLabel: String,
        state: ConnectionState,
    ): Notification {
        val statusText = when (state) {
            is ConnectionState.Online -> "Online · $gatewayLabel"
            is ConnectionState.Connecting -> "Connecting to $gatewayLabel..."
            is ConnectionState.Authenticating -> "Authenticating with $gatewayLabel..."
            is ConnectionState.Reconnecting ->
                "Reconnecting to $gatewayLabel (attempt ${state.attempt})..."
            is ConnectionState.AuthFailed -> "Authentication failed · $gatewayLabel"
            is ConnectionState.UpgradeRequired -> "App upgrade required · $gatewayLabel"
            is ConnectionState.Disconnected -> "Disconnected · $gatewayLabel"
        }

        val openAppIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentPendingIntent = PendingIntent.getActivity(
            this,
            0,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val stopIntent = Intent(this, GatewayMonitorService::class.java).apply {
            action = ACTION_STOP
        }
        val stopPendingIntent = PendingIntent.getService(
            this,
            1,
            stopIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        return NotificationCompat.Builder(this, WakuMobileApp.CHANNEL_MONITOR)
            .setVisibility(NotificationCompat.VISIBILITY_SECRET)
            .setSmallIcon(android.R.drawable.stat_notify_sync_noanim)
            .setContentTitle("Narel CLI Monitor")
            .setContentText(statusText)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setContentIntent(contentPendingIntent)
            .addAction(0, "Stop", stopPendingIntent)
            .build()
    }

    private fun postAttentionNotification(event: AttentionNotificationEvent) {
        val kindLabel = when (event.kind) {
            MobileAttentionKind.BELL -> "Bell"
            MobileAttentionKind.NOTIFICATION -> "Needs Reply"
            MobileAttentionKind.COMMAND_FAILED -> "Command Failed"
            MobileAttentionKind.UNKNOWN -> "Attention"
        }

        val deepLinkIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra(MainActivity.EXTRA_HOST_ID, event.hostId)
            putExtra(MainActivity.EXTRA_SESSION_ID, event.sessionId)
        }
        val notificationId = ATTENTION_NOTIFICATION_BASE_ID +
            ((event.hostId.hashCode() * 31 + event.sessionId.hashCode()) and 0x7FFF)

        val pendingIntent = PendingIntent.getActivity(
            this,
            notificationId,
            deepLinkIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val locked = (application as WakuMobileApp).repository.preferences.value.biometricLockEnabled
        val bodyText = if (locked) "Unlock Narel Mobile to view this conversation." else event.summary?.takeIf { it.isNotBlank() }
            ?: "${event.hostName} · Tap to open CLI conversation"

        val notification = NotificationCompat.Builder(this, WakuMobileApp.CHANNEL_ATTENTION)
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setVisibility(NotificationCompat.VISIBILITY_SECRET)
            .setContentTitle(if (locked) "CLI needs attention" else "[$kindLabel] ${event.sessionTitle}")
            .setContentText(bodyText)
            .setStyle(NotificationCompat.BigTextStyle().bigText(bodyText))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setAutoCancel(true)
            .setContentIntent(pendingIntent)
            .build()

        postNotification(notificationId, notification)
    }

    private fun postNotification(id: Int, notification: Notification) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) return
        try {
            NotificationManagerCompat.from(this).notify(id, notification)
        } catch (_: SecurityException) {
            // Permission can be revoked between the check and the binder call.
        }
    }

    companion object {
        private const val MONITOR_NOTIFICATION_ID = 1001
        private const val ATTENTION_NOTIFICATION_BASE_ID = 2000
        private const val ACTION_STOP = "com.waku.mobile.action.STOP_MONITOR"

        fun start(context: Context) {
            val intent = Intent(context.applicationContext, GatewayMonitorService::class.java)
            try {
                ContextCompat.startForegroundService(context.applicationContext, intent)
            } catch (_: IllegalStateException) {
                (context.applicationContext as WakuMobileApp).repository.updatePreferences {
                    it.copy(monitorServiceEnabled = false)
                }
            }
        }

        fun stop(context: Context) {
            val intent = Intent(context.applicationContext, GatewayMonitorService::class.java)
            context.applicationContext.stopService(intent)
        }
    }
}
