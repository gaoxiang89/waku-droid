package com.waku.mobile.data

import android.content.Context
import android.util.Log
import com.waku.mobile.BuildConfig
import com.waku.mobile.terminal.RemoteTerminalBridge
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.GatewayHelloInfo
import uniffi.waku_mobile_core.MobileAttentionKind
import uniffi.waku_mobile_core.MobileClient
import uniffi.waku_mobile_core.MobileClientConfig
import uniffi.waku_mobile_core.MobileEventListener
import uniffi.waku_mobile_core.MobileException
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobileHostSummary
import uniffi.waku_mobile_core.MobileOpenedTerminal
import uniffi.waku_mobile_core.MobilePermissionTier
import uniffi.waku_mobile_core.MobileResizeController
import uniffi.waku_mobile_core.MobileSessionSummary
import uniffi.waku_mobile_core.MobileStagedAttachment
import uniffi.waku_mobile_core.MobileTerminalSnapshot
import uniffi.waku_mobile_core.PairResult
import uniffi.waku_mobile_core.pairGateway
import uniffi.waku_mobile_core.parsePairingUri

data class ActiveTerminalState(
    val hostId: String,
    val sessionId: String,
    val runtimeId: String,
    val cols: Int = RemoteTerminalBridge.DEFAULT_COLS,
    val rows: Int = RemoteTerminalBridge.DEFAULT_ROWS,
    val exited: Boolean = false,
    val controlledBy: MobileResizeController = MobileResizeController.UNCONTROLLED,
    val displayMode: TerminalDisplayMode = TerminalDisplayMode.FOLLOW_DESKTOP,
    val inputMode: TerminalInputMode = TerminalInputMode.COMPOSER,
    val attaching: Boolean = true,
    val uploadingAttachment: Boolean = false,
) {
    val key: String get() = sessionKey(hostId, sessionId)
}

data class AttentionNotificationEvent(
    val hostId: String,
    val sessionId: String,
    val sessionTitle: String,
    val hostName: String,
    val kind: MobileAttentionKind,
    val summary: String?,
)

fun sessionKey(hostId: String, sessionId: String): String = "$hostId::$sessionId"

/**
 * Central repository owning the UniFFI [MobileClient] lifecycle, [MobileEventListener] callbacks,
 * Android Keystore persistence ([GatewayStorage]), and the active [RemoteTerminalBridge].
 */
class GatewayRepository(
    context: Context,
    private val storage: GatewayStorage,
) : MobileEventListener {

    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val clientLock = Any()

    @Volatile
    private var client: MobileClient? = null

    @Volatile
    private var connectedGatewayId: String? = null

    private val _gateways = MutableStateFlow<List<PairedGateway>>(emptyList())
    val gateways: StateFlow<List<PairedGateway>> = _gateways.asStateFlow()

    private val _activeGateway = MutableStateFlow<PairedGateway?>(null)
    val activeGateway: StateFlow<PairedGateway?> = _activeGateway.asStateFlow()

    private val _preferences = MutableStateFlow(AppPreferences())
    val preferences: StateFlow<AppPreferences> = _preferences.asStateFlow()

    private val _connectionState = MutableStateFlow<ConnectionState>(ConnectionState.Disconnected)
    val connectionState: StateFlow<ConnectionState> = _connectionState.asStateFlow()

    private val _helloInfo = MutableStateFlow<GatewayHelloInfo?>(null)
    val helloInfo: StateFlow<GatewayHelloInfo?> = _helloInfo.asStateFlow()

    private val _hosts = MutableStateFlow<List<MobileHostSummary>>(emptyList())
    val hosts: StateFlow<List<MobileHostSummary>> = _hosts.asStateFlow()

    private val _sessions = MutableStateFlow<List<MobileSessionSummary>>(emptyList())
    val sessions: StateFlow<List<MobileSessionSummary>> = _sessions.asStateFlow()

    private val _activeTerminal = MutableStateFlow<ActiveTerminalState?>(null)
    val activeTerminal: StateFlow<ActiveTerminalState?> = _activeTerminal.asStateFlow()

    private val _composerDrafts = MutableStateFlow<Map<String, String>>(emptyMap())
    val composerDrafts: StateFlow<Map<String, String>> = _composerDrafts.asStateFlow()

    private val _attentionEvents = MutableSharedFlow<AttentionNotificationEvent>(extraBufferCapacity = 32)
    val attentionEvents: SharedFlow<AttentionNotificationEvent> = _attentionEvents.asSharedFlow()

    private val _toastMessages = MutableSharedFlow<String>(extraBufferCapacity = 32)
    val toastMessages: SharedFlow<String> = _toastMessages.asSharedFlow()

    val terminalBridge: RemoteTerminalBridge = RemoteTerminalBridge(
        onEmulatorReplyBytes = { replyBytes ->
            // Only forward emulator replies (e.g. DSR/DA) when online and writable
            val active = _activeTerminal.value ?: return@RemoteTerminalBridge
            if (!isReadOnlyDevice() && _connectionState.value is ConnectionState.Online && !active.exited) {
                scope.launch {
                    runCatching {
                        client?.writeTerminal(
                            active.hostId,
                            active.sessionId,
                            active.runtimeId,
                            replyBytes,
                        )
                    }
                }
            }
        },
        onCopyToClipboard = { text ->
            copyTextToAndroidClipboard(text)
            _toastMessages.tryEmit("Copied terminal selection to clipboard")
        },
    )

    init {
        val loadedPrefs = storage.loadPreferences()
        _preferences.value = loadedPrefs
        val loadedGateways = storage.loadGateways()
        applyGateways(loadedGateways)
        loadedGateways.firstOrNull { it.active }?.let { active ->
            connectGateway(active)
        }
    }

    fun isReadOnlyDevice(): Boolean {
        val liveTier = _helloInfo.value?.permissionTier
        if (liveTier != null) {
            return liveTier == MobilePermissionTier.READ_ONLY
        }
        return _activeGateway.value?.isReadOnly ?: true
    }

    fun notifyNetworkChanged() {
        val current = synchronized(clientLock) { client }
        current?.notifyNetworkChanged()
    }

    fun resumeAttachedTerminals() {
        val current = synchronized(clientLock) { client } ?: return
        scope.launch {
            runCatching { current.resumeAttachedTerminals() }
                .onFailure { err -> Log.d(TAG, "resumeAttachedTerminals skipped: ${err.message}") }
        }
    }

    fun reconnectActiveGateway() {
        val current = synchronized(clientLock) { client }
        if (current != null) {
            scope.launch {
                runCatching { current.connect() }
                    .onFailure { err -> emitError("Reconnect failed: ${formatException(err)}") }
            }
        } else {
            _activeGateway.value?.let { connectGateway(it) }
        }
    }

    fun switchGateway(gatewayId: String) {
        val updated = storage.setActiveGateway(gatewayId)
        applyGateways(updated)
        val active = updated.firstOrNull { it.active }
        if (active != null) {
            connectGateway(active)
        } else {
            disconnectClient()
        }
    }

    fun removeGateway(gatewayId: String) {
        val wasActive = _activeGateway.value?.gatewayId == gatewayId
        val remaining = storage.removeGateway(gatewayId)
        applyGateways(remaining)
        if (wasActive) {
            val next = remaining.firstOrNull { it.active }
            if (next != null) {
                connectGateway(next)
            } else {
                disconnectClient()
            }
        }
    }

    suspend fun pairFromUri(uri: String, deviceName: String): Result<PairedGateway> =
        withContext(Dispatchers.IO) {
            runCatching {
                val parsed = parsePairingUri(uri.trim())
                val result = pairGateway(parsed.gatewayUrl, parsed.secret, deviceName.trim())
                persistAndConnectPairResult(result)
            }.onFailure { err ->
                Log.w(TAG, "pairFromUri failed: ${err.message}")
            }
        }

    suspend fun pairManual(
        gatewayUrl: String,
        secret: String,
        deviceName: String,
    ): Result<PairedGateway> = withContext(Dispatchers.IO) {
        runCatching {
            val result = pairGateway(gatewayUrl.trim(), secret.trim(), deviceName.trim())
            persistAndConnectPairResult(result)
        }.onFailure { err ->
            Log.w(TAG, "pairManual failed: ${err.message}")
        }
    }

    private fun persistAndConnectPairResult(result: PairResult): PairedGateway {
        val paired = PairedGateway(
            gatewayId = result.gatewayId,
            gatewayUrl = result.gatewayUrl,
            deviceId = result.deviceId,
            token = result.token,
            deviceName = result.deviceName,
            permissionTier = result.permissionTier.name,
            protocolVersion = result.protocolVersion.toInt(),
            active = true,
        )
        val updated = storage.upsertGateway(paired, makeActive = true)
        applyGateways(updated)
        connectGateway(paired)
        _toastMessages.tryEmit("Paired with ${paired.displayHost}")
        return paired
    }

    fun connectGateway(gateway: PairedGateway) {
        scope.launch {
            disconnectClientInternal()
            _helloInfo.value = null
            _hosts.value = emptyList()
            _sessions.value = emptyList()
            _activeTerminal.value = null
            terminalBridge.clear()

            val config = MobileClientConfig(
                gatewayUrl = gateway.gatewayUrl,
                token = gateway.token,
                deviceId = gateway.deviceId,
                appVersion = BuildConfig.VERSION_NAME,
            )

            try {
                val created = MobileClient(config, this@GatewayRepository)
                synchronized(clientLock) {
                    client = created
                    connectedGatewayId = gateway.gatewayId
                }
                created.connect()
            } catch (err: Throwable) {
                Log.e(TAG, "Failed to initialize MobileClient", err)
                _connectionState.value = ConnectionState.Disconnected
                emitError("Connection error: ${formatException(err)}")
            }
        }
    }

    fun disconnectClient() {
        scope.launch {
            disconnectClientInternal()
            _connectionState.value = ConnectionState.Disconnected
            _helloInfo.value = null
            _hosts.value = emptyList()
            _sessions.value = emptyList()
            _activeTerminal.value = null
        }
    }

    private fun disconnectClientInternal() {
        val previous = synchronized(clientLock) {
            val prev = client
            client = null
            connectedGatewayId = null
            prev
        }
        if (previous != null) {
            runCatching { previous.disconnect() }
            runCatching { previous.close() }
        }
    }

    suspend fun refreshHostsAndSessions(): Result<Unit> = withContext(Dispatchers.IO) {
        val current = synchronized(clientLock) { client }
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))
        runCatching {
            val freshHosts = current.listHosts()
            _hosts.value = freshHosts
            val freshSessions = current.listSessions(null)
            _sessions.value = freshSessions
        }.onFailure { err ->
            emitError("Refresh failed: ${formatException(err)}")
        }
    }

    suspend fun reconnectHost(hostId: String): Result<Unit> = withContext(Dispatchers.IO) {
        val current = synchronized(clientLock) { client }
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))
        runCatching {
            current.reconnectHost(hostId)
            _toastMessages.tryEmit("Reconnecting host...")
        }.onFailure { err ->
            emitError("Reconnect host failed: ${formatException(err)}")
        }
    }

    suspend fun openTerminal(
        projectId: String,
        cols: Int = RemoteTerminalBridge.DEFAULT_COLS,
        rows: Int = RemoteTerminalBridge.DEFAULT_ROWS,
    ): Result<MobileOpenedTerminal> = withContext(Dispatchers.IO) {
        if (isReadOnlyDevice()) {
            val err = IllegalStateException("Read-only device cannot open new terminals")
            emitError(err.message!!)
            return@withContext Result.failure(err)
        }
        val current = synchronized(clientLock) { client }
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))
        runCatching {
            val opened = current.openTerminal(
                projectId = projectId,
                cols = cols.coerceIn(16, 512).toUShort(),
                rows = rows.coerceIn(6, 256).toUShort(),
            )
            opened.session?.let { summary ->
                upsertSessionSummary(summary)
            }
            opened
        }.onFailure { err ->
            emitError("Open terminal failed: ${formatException(err)}")
        }
    }

    suspend fun attachToSession(
        hostId: String,
        sessionId: String,
        runtimeId: String,
    ): Result<MobileTerminalSnapshot> = withContext(Dispatchers.IO) {
        val current = synchronized(clientLock) { client }
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))

        val previous = _activeTerminal.value
        if (previous != null && (previous.hostId != hostId || previous.sessionId != sessionId)) {
            runCatching { current.detachTerminal(previous.hostId, previous.sessionId) }
        }

        val summary = _sessions.value.firstOrNull {
            it.hostId == hostId && it.sessionId == sessionId
        }

        terminalBridge.clear()
        _activeTerminal.value = ActiveTerminalState(
            hostId = hostId,
            sessionId = sessionId,
            runtimeId = runtimeId,
            exited = summary?.exited ?: false,
            displayMode = TerminalDisplayMode.FOLLOW_DESKTOP,
            inputMode = TerminalInputMode.COMPOSER,
            attaching = true,
        )

        // Acknowledge desktop attention badge if needed
        if (summary?.needsAttention == true) {
            scope.launch {
                runCatching { current.ackSessionAttention(hostId, sessionId) }
            }
        }

        runCatching {
            val snapshot = current.attachTerminal(hostId, sessionId, runtimeId, null)
            applySnapshotIfActive(snapshot)
            snapshot
        }.onFailure { err ->
            _activeTerminal.update { state ->
                if (state?.hostId == hostId && state.sessionId == sessionId) {
                    state.copy(attaching = false)
                } else {
                    state
                }
            }
            emitError("Attach failed: ${formatException(err)}")
        }
    }

    fun detachActiveTerminal() {
        val active = _activeTerminal.value ?: return
        _activeTerminal.value = null
        val current = synchronized(clientLock) { client } ?: return
        scope.launch {
            runCatching { current.detachTerminal(active.hostId, active.sessionId) }
        }
    }

    fun updateComposerDraft(hostId: String, sessionId: String, text: String) {
        val key = sessionKey(hostId, sessionId)
        _composerDrafts.update { drafts ->
            if (text.isEmpty()) drafts - key else drafts + (key to text)
        }
    }

    fun setDisplayMode(mode: TerminalDisplayMode) {
        _activeTerminal.update { current ->
            current?.copy(displayMode = mode)
        }
    }

    fun setInputMode(mode: TerminalInputMode) {
        _activeTerminal.update { current ->
            current?.copy(inputMode = mode)
        }
    }

    /**
     * Weak-network-safe chat composer submission:
     * Never clears the draft on error so the user can review and retry after reconnect.
     */
    suspend fun sendComposerMessage(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        text: String,
        bracketedPaste: Boolean = true,
    ): Result<Unit> = withContext(Dispatchers.IO) {
        if (isReadOnlyDevice()) {
            val err = IllegalStateException("Read-only device cannot send terminal input")
            emitError(err.message!!)
            return@withContext Result.failure(err)
        }
        val current = synchronized(clientLock) { client }
        if (current == null || _connectionState.value !is ConnectionState.Online) {
            val err = IllegalStateException("Connection unavailable — draft preserved")
            emitError(err.message!!)
            return@withContext Result.failure(err)
        }
        runCatching {
            current.sendComposerMessage(hostId, sessionId, runtimeId, text, bracketedPaste)
            updateComposerDraft(hostId, sessionId, "")
        }.onFailure { err ->
            emitError("Send failed (draft preserved): ${formatException(err)}")
        }
    }

    /**
     * Weak-network-safe raw PTY byte write (Direct PTY keys & quick-action pills).
     */
    suspend fun writeTerminalBytes(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        bytes: ByteArray,
    ): Result<Unit> = withContext(Dispatchers.IO) {
        if (isReadOnlyDevice()) {
            val err = IllegalStateException("Read-only device cannot send terminal input")
            emitError(err.message!!)
            return@withContext Result.failure(err)
        }
        val current = synchronized(clientLock) { client }
        if (current == null || _connectionState.value !is ConnectionState.Online) {
            val err = IllegalStateException("Reconnecting — input paused")
            emitError(err.message!!)
            return@withContext Result.failure(err)
        }
        runCatching {
            current.writeTerminal(hostId, sessionId, runtimeId, bytes)
        }.onFailure { err ->
            emitError("Input not sent: ${formatException(err)}")
        }
    }

    suspend fun resizeActiveTerminal(
        cols: Int,
        rows: Int,
        takeover: Boolean,
    ): Result<Unit> = withContext(Dispatchers.IO) {
        val active = _activeTerminal.value
            ?: return@withContext Result.failure(IllegalStateException("No active terminal"))
        if (isReadOnlyDevice()) {
            return@withContext Result.failure(IllegalStateException("Read-only device cannot resize PTY"))
        }
        if (active.controlledBy == MobileResizeController.REMOTE_DESKTOP) {
            emitError("Dimensions are controlled by the remote desktop")
            return@withContext Result.failure(IllegalStateException("Remote desktop controls dimensions"))
        }
        val current = synchronized(clientLock) { client }
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))

        val safeCols = cols.coerceIn(RemoteTerminalBridge.MIN_COLS, RemoteTerminalBridge.MAX_COLS)
        val safeRows = rows.coerceIn(RemoteTerminalBridge.MIN_ROWS, RemoteTerminalBridge.MAX_ROWS)

        runCatching {
            current.resizeTerminal(
                active.hostId,
                active.sessionId,
                active.runtimeId,
                safeCols.toUShort(),
                safeRows.toUShort(),
                takeover,
            )
            terminalBridge.resize(safeCols, safeRows)
            _activeTerminal.update { state ->
                if (state?.key == active.key) {
                    state.copy(cols = safeCols, rows = safeRows)
                } else {
                    state
                }
            }
        }.onFailure { err ->
            emitError("Resize failed: ${formatException(err)}")
        }
    }

    suspend fun closeTerminal(
        hostId: String,
        sessionId: String,
        runtimeId: String,
    ): Result<Unit> = withContext(Dispatchers.IO) {
        if (isReadOnlyDevice()) {
            val err = IllegalStateException("Read-only device cannot close terminals")
            emitError(err.message!!)
            return@withContext Result.failure(err)
        }
        val current = synchronized(clientLock) { client }
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))
        runCatching {
            current.closeTerminal(hostId, sessionId, runtimeId)
            if (_activeTerminal.value?.key == sessionKey(hostId, sessionId)) {
                _activeTerminal.value = null
            }
            _sessions.update { list ->
                list.filterNot { it.hostId == hostId && it.sessionId == sessionId }
            }
            _toastMessages.tryEmit("Closed CLI terminal")
        }.onFailure { err ->
            emitError("Close terminal failed: ${formatException(err)}")
        }
    }

    suspend fun stageAttachmentIntoComposer(
        hostId: String,
        sessionId: String,
        fileName: String,
        bytes: ByteArray,
    ): Result<MobileStagedAttachment> = withContext(Dispatchers.IO) {
        if (isReadOnlyDevice()) {
            val err = IllegalStateException("Read-only device cannot upload attachments")
            emitError(err.message!!)
            return@withContext Result.failure(err)
        }
        val current = synchronized(clientLock) { client }
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))

        _activeTerminal.update { it?.copy(uploadingAttachment = true) }
        try {
            val staged = current.stageTerminalAttachment(hostId, fileName, bytes)
            val stagedPath = staged.stagedPath
            if (!stagedPath.isNullOrBlank()) {
                val key = sessionKey(hostId, sessionId)
                val existing = _composerDrafts.value[key].orEmpty()
                val separator = if (existing.isEmpty() || existing.endsWith(" ") || existing.endsWith("\n")) "" else " "
                updateComposerDraft(hostId, sessionId, "$existing$separator$stagedPath ")
                _toastMessages.tryEmit("Image staged: $stagedPath")
            } else {
                _toastMessages.tryEmit("Image uploaded")
            }
            Result.success(staged)
        } catch (err: Throwable) {
            emitError("Upload failed: ${formatException(err)}")
            Result.failure(err)
        } finally {
            _activeTerminal.update { it?.copy(uploadingAttachment = false) }
        }
    }

    fun updatePreferences(transform: (AppPreferences) -> AppPreferences) {
        val next = transform(_preferences.value)
        _preferences.value = next
        storage.savePreferences(next)
    }

    // -------------------------------------------------------------------------
    // MobileEventListener implementation (invoked on waku-mobile-events thread)
    // -------------------------------------------------------------------------

    override fun onConnectionStateChanged(state: ConnectionState) {
        _connectionState.value = state
        if (state is ConnectionState.Online) {
            scope.launch { refreshHostsAndSessions() }
        }
    }

    override fun onHello(info: GatewayHelloInfo) {
        _helloInfo.value = info
        val updated = storage.updateGatewayMetadata(
            gatewayId = info.gatewayId,
            deviceName = info.deviceName,
            permissionTier = info.permissionTier.name,
            protocolVersion = info.protocolVersion.toInt(),
        )
        applyGateways(updated)
    }

    override fun onHostsUpdated(hosts: List<MobileHostSummary>) {
        _hosts.value = hosts
    }

    override fun onHostStateChanged(hostId: String, state: MobileHostConnectionState) {
        _hosts.update { list ->
            list.map { host ->
                if (host.id == hostId) host.copy(state = state) else host
            }
        }
    }

    override fun onSessionsUpdated(sessions: List<MobileSessionSummary>) {
        _sessions.value = sessions
    }

    override fun onSessionUpdated(session: MobileSessionSummary) {
        upsertSessionSummary(session)
    }

    override fun onSessionRemoved(hostId: String, sessionId: String) {
        _sessions.update { list ->
            list.filterNot { it.hostId == hostId && it.sessionId == sessionId }
        }
        _activeTerminal.update { active ->
            if (active != null && active.hostId == hostId && active.sessionId == sessionId) {
                active.copy(exited = true)
            } else {
                active
            }
        }
    }

    override fun onSessionAttention(
        hostId: String,
        sessionId: String,
        kind: MobileAttentionKind,
        summary: String?,
    ) {
        val matchingSession = _sessions.value.firstOrNull {
            it.hostId == hostId && it.sessionId == sessionId
        }
        if (matchingSession != null && !matchingSession.needsAttention) {
            upsertSessionSummary(matchingSession.copy(needsAttention = true))
        }
        val hostName = _hosts.value.firstOrNull { it.id == hostId }?.name ?: hostId
        val sessionTitle = matchingSession?.title?.takeIf { it.isNotBlank() }
            ?: matchingSession?.cwdDisplay
            ?: "CLI Session"

        _attentionEvents.tryEmit(
            AttentionNotificationEvent(
                hostId = hostId,
                sessionId = sessionId,
                sessionTitle = sessionTitle,
                hostName = hostName,
                kind = kind,
                summary = summary,
            ),
        )
    }

    override fun onTerminalSnapshot(snapshot: MobileTerminalSnapshot) {
        applySnapshotIfActive(snapshot)
    }

    override fun onTerminalOutput(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        offset: ULong,
        data: ByteArray,
    ) {
        val active = _activeTerminal.value ?: return
        if (active.hostId != hostId || active.sessionId != sessionId) return
        terminalBridge.appendOutput(data)
    }

    override fun onTerminalResized(
        hostId: String,
        sessionId: String,
        cols: UShort,
        rows: UShort,
        controlledBy: MobileResizeController,
    ) {
        val active = _activeTerminal.value ?: return
        if (active.hostId != hostId || active.sessionId != sessionId) return
        val intCols = cols.toInt()
        val intRows = rows.toInt()
        terminalBridge.resize(intCols, intRows)
        _activeTerminal.update { current ->
            if (current != null && current.hostId == hostId && current.sessionId == sessionId) {
                current.copy(
                    cols = intCols,
                    rows = intRows,
                    controlledBy = controlledBy,
                )
            } else {
                current
            }
        }
    }

    override fun onTerminalExited(hostId: String, sessionId: String, runtimeId: String) {
        _activeTerminal.update { current ->
            if (current != null && current.hostId == hostId && current.sessionId == sessionId) {
                current.copy(exited = true)
            } else {
                current
            }
        }
        _sessions.update { list ->
            list.map { s ->
                if (s.hostId == hostId && s.sessionId == sessionId) s.copy(exited = true) else s
            }
        }
    }

    override fun onError(message: String) {
        emitError(message)
    }

    // -------------------------------------------------------------------------
    // Helpers
    // -------------------------------------------------------------------------

    private fun applySnapshotIfActive(snapshot: MobileTerminalSnapshot) {
        val active = _activeTerminal.value ?: return
        if (active.hostId != snapshot.hostId || active.sessionId != snapshot.sessionId) return
        val cols = snapshot.cols.toInt()
        val rows = snapshot.rows.toInt()
        terminalBridge.applySnapshot(
            reset = snapshot.reset,
            cols = cols,
            rows = rows,
            data = snapshot.data,
        )
        _activeTerminal.update { current ->
            if (current != null &&
                current.hostId == snapshot.hostId &&
                current.sessionId == snapshot.sessionId
            ) {
                current.copy(
                    runtimeId = snapshot.runtimeId,
                    cols = cols,
                    rows = rows,
                    exited = snapshot.exited,
                    controlledBy = snapshot.controlledBy,
                    attaching = false,
                )
            } else {
                current
            }
        }
    }

    private fun upsertSessionSummary(session: MobileSessionSummary) {
        _sessions.update { current ->
            val idx = current.indexOfFirst {
                it.hostId == session.hostId && it.sessionId == session.sessionId
            }
            if (idx >= 0) {
                current.toMutableList().apply { this[idx] = session }
            } else {
                current + session
            }
        }
    }

    private fun applyGateways(list: List<PairedGateway>) {
        _gateways.value = list
        _activeGateway.value = list.firstOrNull { it.active }
    }

    private fun emitError(message: String) {
        _toastMessages.tryEmit(message)
    }

    private fun copyTextToAndroidClipboard(text: String) {
        runCatching {
            val clipboard = appContext.getSystemService(Context.CLIPBOARD_SERVICE)
                as? android.content.ClipboardManager ?: return
            clipboard.setPrimaryClip(android.content.ClipData.newPlainText("Narel Terminal", text))
        }
    }

    companion object {
        private const val TAG = "GatewayRepository"

        fun formatException(err: Throwable): String {
            return when (err) {
                is MobileException.InvalidPairingUri -> err.message ?: "Invalid pairing URI"
                is MobileException.InsecureUrl -> err.message ?: "Insecure URL rejected"
                is MobileException.InvalidArgument -> err.message ?: "Invalid argument"
                is MobileException.PairingRejected ->
                    "Pairing rejected (HTTP ${err.statusCode}): ${err.message}"
                is MobileException.Network -> err.message ?: "Network error"
                is MobileException.NotConnected -> err.message ?: "Gateway not connected"
                is MobileException.SendFailed -> err.message ?: "Send failed"
                is MobileException.Protocol -> err.message ?: "Protocol error"
                is MobileException.Rpc -> err.message ?: "Gateway error"
                is MobileException.Timeout -> err.message ?: "Request timed out"
                is MobileException.AttachmentTooLarge ->
                    "Attachment too large (${err.sizeBytes} bytes > max ${err.maxBytes} bytes)"
                else -> err.message ?: err.javaClass.simpleName
            }
        }
    }
}
