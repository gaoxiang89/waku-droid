package com.waku.mobile.ui

import android.app.Application
import android.content.ContentResolver
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.provider.OpenableColumns
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.waku.mobile.WakuMobileApp
import com.waku.mobile.data.ActiveTerminalState
import com.waku.mobile.data.AppPreferences
import com.waku.mobile.data.AppThemeMode
import com.waku.mobile.data.GatewayRepository
import com.waku.mobile.data.HostFilter
import com.waku.mobile.data.PairedGateway
import com.waku.mobile.data.PendingDeepLink
import com.waku.mobile.data.QuickActionMacro
import com.waku.mobile.data.TerminalDisplayMode
import com.waku.mobile.data.TerminalInputMode
import com.waku.mobile.platform.GatewayMonitorService
import com.waku.mobile.terminal.RemoteTerminalBridge
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.GatewayHelloInfo
import uniffi.waku_mobile_core.MobileHostSummary
import uniffi.waku_mobile_core.MobileOpenedTerminal
import uniffi.waku_mobile_core.MobileSessionSummary
import uniffi.waku_mobile_core.PairingUri
import uniffi.waku_mobile_core.parsePairingUri
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.charset.StandardCharsets

data class PairingUiState(
    val isPairing: Boolean = false,
    val errorMessage: String? = null,
    val pending: PairingUri? = null,
)

class AppViewModel(application: Application) : AndroidViewModel(application) {

    private val app: WakuMobileApp = application as WakuMobileApp
    val repository: GatewayRepository = app.repository
    val terminalBridge: RemoteTerminalBridge = repository.terminalBridge

    val gateways: StateFlow<List<PairedGateway>> = repository.gateways
    val activeGateway: StateFlow<PairedGateway?> = repository.activeGateway
    val preferences: StateFlow<AppPreferences> = repository.preferences
    val connectionState: StateFlow<ConnectionState> = repository.connectionState
    val helloInfo: StateFlow<GatewayHelloInfo?> = repository.helloInfo
    val hosts: StateFlow<List<MobileHostSummary>> = repository.hosts
    val sessions: StateFlow<List<MobileSessionSummary>> = repository.sessions
    val activeTerminal: StateFlow<ActiveTerminalState?> = repository.activeTerminal
    val composerDrafts: StateFlow<Map<String, String>> = repository.composerDrafts
    val toastMessages: SharedFlow<String> = repository.toastMessages

    private val _hostFilter = MutableStateFlow(HostFilter.ALL)
    val hostFilter: StateFlow<HostFilter> = _hostFilter.asStateFlow()

    private val _pairingState = MutableStateFlow(PairingUiState())
    val pairingState: StateFlow<PairingUiState> = _pairingState.asStateFlow()

    private val _pendingDeepLink = MutableStateFlow<PendingDeepLink?>(null)
    val pendingDeepLink: StateFlow<PendingDeepLink?> = _pendingDeepLink.asStateFlow()

    private val _isRefreshing = MutableStateFlow(false)
    val isRefreshing: StateFlow<Boolean> = _isRefreshing.asStateFlow()

    fun setHostFilter(filter: HostFilter) {
        _hostFilter.value = filter
    }

    fun submitDeepLink(deepLink: PendingDeepLink) {
        _pendingDeepLink.value = deepLink
    }

    fun consumeDeepLink() {
        _pendingDeepLink.value = null
    }

    suspend fun resolveSession(link: PendingDeepLink.OpenSession): MobileSessionSummary? {
        fun find() = sessions.value.firstOrNull {
            it.hostId == link.hostId && it.sessionId == link.sessionId
        }
        find()?.let { return it }
        repository.refreshHostsAndSessions()
        return find()
    }

    fun isReadOnlyDevice(): Boolean = repository.isReadOnlyDevice()

    fun reconnectActiveGateway() {
        repository.reconnectActiveGateway()
    }

    fun refreshAll() {
        viewModelScope.launch {
            _isRefreshing.value = true
            repository.refreshHostsAndSessions()
            _isRefreshing.value = false
        }
    }

    fun reconnectHost(hostId: String) {
        viewModelScope.launch {
            repository.reconnectHost(hostId)
        }
    }

    fun switchGateway(gatewayId: String) {
        repository.switchGateway(gatewayId)
    }

    fun removeGateway(gatewayId: String) {
        repository.removeGateway(gatewayId)
    }

    fun clearPairingError() {
        if (!_pairingState.value.isPairing) _pairingState.value = PairingUiState()
    }

    fun previewPairing(uri: String) {
        if (_pairingState.value.isPairing) return
        _pairingState.value = try {
            PairingUiState(pending = parsePairingUri(uri.trim()))
        } catch (_: Exception) {
            PairingUiState(errorMessage = "Invalid pairing code. Check the HTTPS address and code.")
        }
    }

    fun confirmPairing(deviceName: String, onSuccess: () -> Unit) {
        val target = _pairingState.value.pending ?: return
        pairManual(target.gatewayUrl, target.secret, deviceName, onSuccess)
    }

    fun pairManual(
        gatewayUrl: String,
        secret: String,
        deviceName: String,
        onSuccess: () -> Unit,
    ) {
        if (_pairingState.value.isPairing) return
        _pairingState.value = PairingUiState(isPairing = true)
        viewModelScope.launch {
            val result = repository.pairManual(gatewayUrl, secret, deviceName)
            result.fold(
                onSuccess = {
                    _pairingState.value = PairingUiState(isPairing = false, errorMessage = null)
                    onSuccess()
                },
                onFailure = { err ->
                    _pairingState.value = PairingUiState(
                        isPairing = false,
                        errorMessage = GatewayRepository.formatException(err),
                    )
                },
            )
        }
    }

    fun openNewTerminal(
        projectId: String,
        onOpened: (MobileOpenedTerminal) -> Unit,
    ) {
        viewModelScope.launch {
            val result = repository.openTerminal(projectId)
            result.onSuccess { opened ->
                onOpened(opened)
            }
        }
    }

    fun attachToSession(hostId: String, sessionId: String, runtimeId: String) {
        viewModelScope.launch {
            repository.attachToSession(hostId, sessionId, runtimeId)
        }
    }

    fun detachActiveTerminal() {
        repository.detachActiveTerminal()
    }

    fun updateComposerDraft(hostId: String, sessionId: String, text: String) {
        repository.updateComposerDraft(hostId, sessionId, text)
    }

    fun sendComposerMessage(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        text: String,
        bracketedPaste: Boolean = true,
    ) {
        viewModelScope.launch {
            repository.sendComposerMessage(hostId, sessionId, runtimeId, text, bracketedPaste)
        }
    }

    fun runQuickMacro(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        macro: QuickActionMacro,
    ) {
        viewModelScope.launch {
            if (macro.submitWithEnter) {
                repository.sendComposerMessage(
                    hostId = hostId,
                    sessionId = sessionId,
                    runtimeId = runtimeId,
                    text = macro.payload,
                    bracketedPaste = true,
                )
            } else {
                repository.writeTerminalBytes(
                    hostId = hostId,
                    sessionId = sessionId,
                    runtimeId = runtimeId,
                    bytes = macro.payload.toByteArray(StandardCharsets.UTF_8),
                )
            }
        }
    }

    fun sendRawBytes(hostId: String, sessionId: String, runtimeId: String, bytes: ByteArray) {
        viewModelScope.launch {
            repository.writeTerminalBytes(hostId, sessionId, runtimeId, bytes)
        }
    }

    fun setDisplayMode(mode: TerminalDisplayMode) {
        repository.setDisplayMode(mode)
    }

    fun setInputMode(mode: TerminalInputMode) {
        repository.setInputMode(mode)
    }

    fun requestMobileFitResize(cols: Int, rows: Int) {
        viewModelScope.launch {
            repository.resizeActiveTerminal(cols = cols, rows = rows, takeover = true)
        }
    }

    fun closeTerminal(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        onClosed: () -> Unit,
    ) {
        viewModelScope.launch {
            val result = repository.closeTerminal(hostId, sessionId, runtimeId)
            if (result.isSuccess && activeTerminal.value?.matches(hostId, sessionId, runtimeId) == true) {
                onClosed()
            }
        }
    }

    fun uploadImageAttachment(
        contentResolver: ContentResolver,
        uri: Uri,
        hostId: String,
        sessionId: String,
        capturedPhoto: File? = null,
    ) {
        viewModelScope.launch {
            val gateway = activeGateway.value
            val prepared = withContext(Dispatchers.IO) {
                try {
                    readAndCompressAttachment(contentResolver, uri)
                } catch (_: Exception) {
                    null
                } finally {
                    capturedPhoto?.delete()
                }
            }
            if (gateway?.deviceId != activeGateway.value?.deviceId ||
                gateway?.gatewayId != activeGateway.value?.gatewayId
            ) return@launch
            if (prepared == null) {
                repository.reportImageError()
                return@launch
            }
            val (fileName, bytes) = prepared
            repository.stageAttachmentIntoComposer(
                hostId = hostId,
                sessionId = sessionId,
                fileName = fileName,
                bytes = bytes,
            )
        }
    }

    fun setFontSizeSp(sp: Int) {
        repository.updatePreferences {
            it.copy(
                fontSizeSp = sp.coerceIn(
                    AppPreferences.MIN_FONT_SIZE_SP,
                    AppPreferences.MAX_FONT_SIZE_SP,
                ),
            )
        }
    }

    fun setThemeMode(mode: AppThemeMode) {
        repository.updatePreferences { it.copy(themeMode = mode) }
    }

    fun setKeepScreenOn(enabled: Boolean) {
        repository.updatePreferences { it.copy(keepScreenOn = enabled) }
    }

    fun setBiometricLock(enabled: Boolean) {
        repository.updatePreferences { it.copy(biometricLockEnabled = enabled) }
    }

    fun setMonitorServiceEnabled(enabled: Boolean) {
        repository.updatePreferences { it.copy(monitorServiceEnabled = enabled) }
        if (enabled) {
            GatewayMonitorService.start(app)
        } else {
            GatewayMonitorService.stop(app)
        }
    }

    fun addCustomMacro(label: String, payload: String, submitWithEnter: Boolean) {
        val cleanLabel = label.trim()
        if (cleanLabel.isEmpty()) return
        repository.updatePreferences { prefs ->
            prefs.copy(
                customMacros = prefs.customMacros + QuickActionMacro(
                    label = cleanLabel,
                    payload = payload,
                    submitWithEnter = submitWithEnter,
                ),
            )
        }
    }

    fun deleteCustomMacro(macroId: String) {
        repository.updatePreferences { prefs ->
            prefs.copy(customMacros = prefs.customMacros.filterNot { it.id == macroId })
        }
    }

    internal fun readAndCompressAttachment(
        resolver: ContentResolver,
        uri: Uri,
    ): Pair<String, ByteArray> {
        val rawName = queryDisplayName(resolver, uri) ?: "screenshot.jpg"
        fun open() = requireNotNull(resolver.openInputStream(uri))
        val small = open().use { input ->
            val bytes = ByteArrayOutputStream()
            val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
            while (bytes.size() <= MAX_UNCOMPRESSED_BYTES) {
                val count = input.read(buffer)
                if (count < 0) return@use bytes.toByteArray()
                bytes.write(buffer, 0, count)
            }
            null
        }
        if (small != null) {
            require(small.isNotEmpty())
            return sanitizeFileName(rawName) to small
        }

        val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        open().use { BitmapFactory.decodeStream(it, null, options) }
        require(options.outWidth > 0 && options.outHeight > 0)
        options.inSampleSize = imageSampleSize(options.outWidth, options.outHeight)
        options.inJustDecodeBounds = false
        val bitmap = open().use { requireNotNull(BitmapFactory.decodeStream(it, null, options)) }
        try {
            val out = ByteArrayOutputStream()
            check(bitmap.compress(Bitmap.CompressFormat.JPEG, 85, out))
            require(out.size() in 1..MAX_ATTACHMENT_BYTES)
            return sanitizeFileName(rawName.substringBeforeLast('.') + ".jpg") to out.toByteArray()
        } finally {
            bitmap.recycle()
        }
    }

    private fun queryDisplayName(resolver: ContentResolver, uri: Uri): String? {
        return runCatching {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0 && c.moveToFirst()) c.getString(idx) else null
            }
        }.getOrNull()
    }

    private fun sanitizeFileName(name: String): String {
        val base = name.substringAfterLast('/').substringAfterLast('\\')
        return base.replace(Regex("[^A-Za-z0-9._-]"), "_").ifBlank { "attachment.jpg" }
    }

    companion object {
        private const val MAX_ATTACHMENT_BYTES = 20 * 1024 * 1024
        private const val MAX_UNCOMPRESSED_BYTES = 4 * 1024 * 1024 // 4 MiB threshold for JPEG compression
    }
}

internal fun imageSampleSize(width: Int, height: Int): Int {
    var sample = 1
    while (maxOf(width, height).toLong() > 2048L * sample) sample *= 2
    return sample
}
