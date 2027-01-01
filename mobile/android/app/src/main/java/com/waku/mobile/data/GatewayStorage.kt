package com.waku.mobile.data

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.nio.charset.StandardCharsets
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Android Keystore AES-256-GCM encrypted persistence for paired desktop gateways
 * (containing sensitive per-device bearer tokens) and non-sensitive user preferences.
 */
class GatewayStorage(context: Context) {

    private val appContext = context.applicationContext
    private val prefs: SharedPreferences =
        appContext.getSharedPreferences(PREFS_FILE, Context.MODE_PRIVATE)

    @Synchronized
    fun loadGateways(): List<PairedGateway> {
        val encoded = prefs.getString(KEY_GATEWAYS_ENC, null) ?: return emptyList()
        return parseGatewaysJson(decrypt(encoded))
    }

    @Synchronized
    fun resetGateways() {
        val store = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        if (store.containsAlias(KEY_ALIAS)) store.deleteEntry(KEY_ALIAS)
        prefs.edit().remove(KEY_GATEWAYS_ENC).apply()
    }

    @Synchronized
    fun saveGateways(gateways: List<PairedGateway>) {
        val normalized = normalizeActiveFlag(gateways)
        val json = serializeGatewaysJson(normalized)
        val encrypted = encrypt(json)
        prefs.edit().putString(KEY_GATEWAYS_ENC, encrypted).apply()
    }

    @Synchronized
    fun upsertGateway(gateway: PairedGateway, makeActive: Boolean = true): List<PairedGateway> {
        val existing = loadGateways().toMutableList()
        val updated = existing.map { current ->
            if (makeActive) current.copy(active = false) else current
        }.toMutableList()

        val index = updated.indexOfFirst { it.gatewayId == gateway.gatewayId }
        val entry = gateway.copy(active = makeActive || updated.none { it.active })
        if (index >= 0) {
            updated[index] = entry
        } else {
            updated.add(0, entry)
        }
        saveGateways(updated)
        return loadGateways()
    }

    @Synchronized
    fun setActiveGateway(gatewayId: String): List<PairedGateway> {
        val existing = loadGateways()
        val updated = existing.map { it.copy(active = it.gatewayId == gatewayId) }
        saveGateways(updated)
        return loadGateways()
    }

    @Synchronized
    fun updateGatewayMetadata(
        gatewayId: String,
        deviceName: String,
        permissionTier: String,
        protocolVersion: Int,
    ): List<PairedGateway> {
        val existing = loadGateways()
        val updated = existing.map { gw ->
            if (gw.gatewayId == gatewayId) {
                gw.copy(
                    deviceName = deviceName,
                    permissionTier = permissionTier,
                    protocolVersion = protocolVersion,
                )
            } else {
                gw
            }
        }
        saveGateways(updated)
        return loadGateways()
    }

    @Synchronized
    fun removeGateway(gatewayId: String): List<PairedGateway> {
        val remaining = loadGateways().filterNot { it.gatewayId == gatewayId }
        saveGateways(remaining)
        return loadGateways()
    }

    @Synchronized
    fun loadPreferences(): AppPreferences {
        val fontSize = prefs.getInt(KEY_FONT_SIZE, AppPreferences.DEFAULT_FONT_SIZE_SP)
            .coerceIn(AppPreferences.MIN_FONT_SIZE_SP, AppPreferences.MAX_FONT_SIZE_SP)
        val theme = AppThemeMode.fromStorage(prefs.getString(KEY_THEME_MODE, null))
        val keepScreenOn = prefs.getBoolean(KEY_KEEP_SCREEN_ON, true)
        val biometricLock = prefs.getBoolean(KEY_BIOMETRIC_LOCK, false)
        val monitorService = prefs.getBoolean(KEY_MONITOR_SERVICE, false)
        val macrosJson = prefs.getString(KEY_CUSTOM_MACROS, null)
        val macros = if (macrosJson == null) {
            AppPreferences.defaultCustomMacros()
        } else {
            parseMacrosJson(macrosJson)
        }
        return AppPreferences(
            fontSizeSp = fontSize,
            themeMode = theme,
            keepScreenOn = keepScreenOn,
            biometricLockEnabled = biometricLock,
            monitorServiceEnabled = monitorService,
            customMacros = macros,
        )
    }

    @Synchronized
    fun savePreferences(preferences: AppPreferences) {
        prefs.edit()
            .putInt(
                KEY_FONT_SIZE,
                preferences.fontSizeSp.coerceIn(
                    AppPreferences.MIN_FONT_SIZE_SP,
                    AppPreferences.MAX_FONT_SIZE_SP,
                ),
            )
            .putString(KEY_THEME_MODE, preferences.themeMode.storageValue)
            .putBoolean(KEY_KEEP_SCREEN_ON, preferences.keepScreenOn)
            .putBoolean(KEY_BIOMETRIC_LOCK, preferences.biometricLockEnabled)
            .putBoolean(KEY_MONITOR_SERVICE, preferences.monitorServiceEnabled)
            .putString(KEY_CUSTOM_MACROS, serializeMacrosJson(preferences.customMacros))
            .apply()
    }

    private fun normalizeActiveFlag(gateways: List<PairedGateway>): List<PairedGateway> {
        if (gateways.isEmpty()) return emptyList()
        val activeIndex = gateways.indexOfFirst { it.active }.takeIf { it >= 0 } ?: 0
        return gateways.mapIndexed { idx, gw -> gw.copy(active = idx == activeIndex) }
    }

    private fun getOrCreateSecretKey(): SecretKey {
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val existing = keyStore.getKey(KEY_ALIAS, null) as? SecretKey
        if (existing != null) {
            return existing
        }
        val keyGenerator = KeyGenerator.getInstance(
            KeyProperties.KEY_ALGORITHM_AES,
            ANDROID_KEYSTORE,
        )
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setRandomizedEncryptionRequired(true)
            .build()
        keyGenerator.init(spec)
        return keyGenerator.generateKey()
    }

    private fun encrypt(plaintext: String): String {
        val cipher = Cipher.getInstance(AES_GCM_TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateSecretKey())
        val iv = cipher.iv
        val ciphertext = cipher.doFinal(plaintext.toByteArray(StandardCharsets.UTF_8))
        val payload = ByteArray(1 + iv.size + ciphertext.size)
        payload[0] = iv.size.toByte()
        System.arraycopy(iv, 0, payload, 1, iv.size)
        System.arraycopy(ciphertext, 0, payload, 1 + iv.size, ciphertext.size)
        return Base64.encodeToString(payload, Base64.NO_WRAP)
    }

    private fun decrypt(encoded: String): String {
        val payload = Base64.decode(encoded, Base64.NO_WRAP)
        if (payload.size < 1 + GCM_IV_LEN) {
            throw IllegalStateException("Corrupted encrypted gateway payload")
        }
        val ivLen = payload[0].toInt() and 0xFF
        if (ivLen <= 0 || payload.size <= 1 + ivLen) {
            throw IllegalStateException("Invalid GCM IV length")
        }
        val iv = payload.copyOfRange(1, 1 + ivLen)
        val ciphertext = payload.copyOfRange(1 + ivLen, payload.size)
        val cipher = Cipher.getInstance(AES_GCM_TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, getOrCreateSecretKey(), GCMParameterSpec(GCM_TAG_BITS, iv))
        val plaintext = cipher.doFinal(ciphertext)
        return String(plaintext, StandardCharsets.UTF_8)
    }

    private fun serializeGatewaysJson(gateways: List<PairedGateway>): String {
        val arr = JSONArray()
        for (gw in gateways) {
            arr.put(
                JSONObject().apply {
                    put("gatewayId", gw.gatewayId)
                    put("gatewayUrl", gw.gatewayUrl)
                    put("deviceId", gw.deviceId)
                    put("token", gw.token)
                    put("deviceName", gw.deviceName)
                    put("permissionTier", gw.permissionTier)
                    put("protocolVersion", gw.protocolVersion)
                    put("active", gw.active)
                },
            )
        }
        return arr.toString()
    }

    private fun parseGatewaysJson(json: String): List<PairedGateway> {
        val arr = JSONArray(json)
        val result = ArrayList<PairedGateway>(arr.length())
        for (i in 0 until arr.length()) {
            val obj = arr.getJSONObject(i)
            val gatewayId = obj.getString("gatewayId")
            val gatewayUrl = obj.getString("gatewayUrl")
            val deviceId = obj.getString("deviceId")
            val token = obj.getString("token")
            require(listOf(gatewayId, gatewayUrl, deviceId, token).none { it.isBlank() })
            result.add(
                PairedGateway(
                    gatewayId = gatewayId,
                    gatewayUrl = gatewayUrl,
                    deviceId = deviceId,
                    token = token,
                    deviceName = obj.optString("deviceName", "Android"),
                    permissionTier = obj.optString("permissionTier", "READ_ONLY"),
                    protocolVersion = obj.optInt("protocolVersion", 1),
                    active = obj.optBoolean("active", false),
                ),
            )
        }
        return normalizeActiveFlag(result)
    }

    private fun serializeMacrosJson(macros: List<QuickActionMacro>): String {
        val arr = JSONArray()
        for (m in macros) {
            arr.put(
                JSONObject().apply {
                    put("id", m.id)
                    put("label", m.label)
                    put("payload", m.payload)
                    put("submitWithEnter", m.submitWithEnter)
                },
            )
        }
        return arr.toString()
    }

    private fun parseMacrosJson(json: String): List<QuickActionMacro> {
        val arr = runCatching { JSONArray(json) }.getOrNull() ?: return emptyList()
        val result = ArrayList<QuickActionMacro>(arr.length())
        for (i in 0 until arr.length()) {
            val obj = arr.optJSONObject(i) ?: continue
            val label = obj.optString("label").takeIf { it.isNotBlank() } ?: continue
            val payload = obj.optString("payload")
            result.add(
                QuickActionMacro(
                    id = obj.optString("id").ifBlank { "macro-$i" },
                    label = label,
                    payload = payload,
                    submitWithEnter = obj.optBoolean("submitWithEnter", true),
                ),
            )
        }
        return result
    }

    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "waku_mobile_gateway_aes256_gcm_v1"
        private const val AES_GCM_TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_IV_LEN = 12
        private const val GCM_TAG_BITS = 128

        private const val PREFS_FILE = "waku_mobile_secure_store"
        private const val KEY_GATEWAYS_ENC = "paired_gateways_aes_gcm"
        private const val KEY_FONT_SIZE = "pref_font_size_sp"
        private const val KEY_THEME_MODE = "pref_theme_mode"
        private const val KEY_KEEP_SCREEN_ON = "pref_keep_screen_on"
        private const val KEY_BIOMETRIC_LOCK = "pref_biometric_lock"
        private const val KEY_MONITOR_SERVICE = "pref_monitor_service"
        private const val KEY_CUSTOM_MACROS = "pref_custom_macros"
    }
}
