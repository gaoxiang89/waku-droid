package com.waku.mobile.platform

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Listens for Android network transitions (e.g., Wi-Fi <-> 5G, VPN reconnect, network restored)
 * via [ConnectivityManager.NetworkCallback] and immediately triggers [onNetworkChanged], which
 * calls `MobileClient.notifyNetworkChanged()` to cancel reconnect backoff or probe a half-open
 * WebSocket.
 */
class NetworkMonitor(
    context: Context,
    private val onNetworkChanged: () -> Unit,
) {
    private val connectivityManager =
        context.applicationContext.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager

    private val registered = AtomicBoolean(false)

    @Volatile
    private var lastActiveNetworkHandle: Long? = null

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            val handle = network.networkHandle
            val previous = lastActiveNetworkHandle
            lastActiveNetworkHandle = handle
            if (previous != handle) {
                Log.i(TAG, "Network available/changed (handle=$handle); notifying MobileClient")
                onNetworkChanged()
            }
        }

        override fun onCapabilitiesChanged(
            network: Network,
            networkCapabilities: NetworkCapabilities,
        ) {
            val validated = networkCapabilities.hasCapability(
                NetworkCapabilities.NET_CAPABILITY_VALIDATED,
            )
            if (validated && lastActiveNetworkHandle != network.networkHandle) {
                lastActiveNetworkHandle = network.networkHandle
                Log.i(TAG, "Validated network switched; notifying MobileClient")
                onNetworkChanged()
            }
        }

        override fun onLost(network: Network) {
            if (lastActiveNetworkHandle == network.networkHandle) {
                lastActiveNetworkHandle = null
                Log.i(TAG, "Active network lost; notifying MobileClient")
                onNetworkChanged()
            }
        }
    }

    fun start() {
        if (!registered.compareAndSet(false, true)) return
        runCatching {
            connectivityManager.registerDefaultNetworkCallback(callback)
        }.onFailure {
            // Fallback for OEMs where registerDefaultNetworkCallback may fail
            runCatching {
                val request = NetworkRequest.Builder()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .build()
                connectivityManager.registerNetworkCallback(request, callback)
            }.onFailure { fallbackErr ->
                registered.set(false)
                Log.e(TAG, "Failed to register NetworkCallback", fallbackErr)
            }
        }
    }

    fun stop() {
        if (!registered.compareAndSet(true, false)) return
        runCatching {
            connectivityManager.unregisterNetworkCallback(callback)
        }.onFailure { err ->
            Log.w(TAG, "Failed to unregister NetworkCallback", err)
        }
    }

    companion object {
        private const val TAG = "NetworkMonitor"
    }
}
