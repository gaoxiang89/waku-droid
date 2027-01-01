package com.waku.mobile

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.os.Build
import com.waku.mobile.data.GatewayRepository
import com.waku.mobile.data.GatewayStorage
import com.waku.mobile.platform.NetworkMonitor

class WakuMobileApp : Application() {

    lateinit var storage: GatewayStorage
        private set

    lateinit var repository: GatewayRepository
        private set

    lateinit var networkMonitor: NetworkMonitor
        private set

    override fun onCreate() {
        super.onCreate()
        createNotificationChannels()
        storage = GatewayStorage(this)
        repository = GatewayRepository(this, storage)
        networkMonitor = NetworkMonitor(this) {
            repository.notifyNetworkChanged()
        }
        networkMonitor.start()
    }

    override fun onTerminate() {
        networkMonitor.stop()
        super.onTerminate()
    }

    private fun createNotificationChannels() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = getSystemService(NotificationManager::class.java) ?: return

        val monitorChannel = NotificationChannel(
            CHANNEL_MONITOR,
            getString(R.string.monitor_channel_name),
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = getString(R.string.monitor_channel_desc)
            setShowBadge(false)
        }

        val attentionChannel = NotificationChannel(
            CHANNEL_ATTENTION,
            getString(R.string.attention_channel_name),
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = getString(R.string.attention_channel_desc)
        }

        manager.createNotificationChannel(monitorChannel)
        manager.createNotificationChannel(attentionChannel)
    }

    companion object {
        const val CHANNEL_MONITOR = "waku_gateway_monitor"
        const val CHANNEL_ATTENTION = "waku_cli_attention"
    }
}
