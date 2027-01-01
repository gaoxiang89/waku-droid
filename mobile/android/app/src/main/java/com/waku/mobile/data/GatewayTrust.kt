package com.waku.mobile.data

import android.content.Context
import java.security.KeyStore
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509TrustManager
import uniffi.waku_mobile_core.configureGatewayTrust

internal object GatewayTrust {
    private var initialized = false

    @Synchronized
    fun initialize(context: Context) {
        if (initialized) return
        val factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm())
        factory.init(null as KeyStore?)
        val manager = factory.trustManagers.filterIsInstance<X509TrustManager>().single()
        val assets = context.assets
        val files = assets.list("").orEmpty()
        val privateHost = if ("gateway-ca-host.txt" in files) {
            assets.open("gateway-ca-host.txt").bufferedReader().use { it.readText().trim() }
        } else null
        val privateCa = if ("gateway-ca.der" in files) {
            assets.open("gateway-ca.der").use { it.readBytes() }
        } else null
        configureGatewayTrust(manager.acceptedIssuers.map { it.encoded }, privateHost, privateCa)
        initialized = true
    }
}
