package com.waku.mobile.data

import android.content.Context
import android.util.Log
import androidx.annotation.MainThread
import androidx.annotation.VisibleForTesting
import com.waku.mobile.BuildConfig
import com.waku.mobile.terminal.RemoteTerminalBridge
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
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

data class ActiveTerminalState(
    val hostId: String,
    val sessionId: String,
    val runtimeId: String,
    val cols: Int = RemoteTerminalBridge.DEFAULT_COLS,
    val rows: Int = RemoteTerminalBridge.DEFAULT_ROWS,
    val exited: Boolean = false,
    val controlledBy: MobileResizeController = MobileResizeController.UNCONTROLLED,
    val displayMode: TerminalDisplayMode = TerminalDisplayMode.FOLLOW_DESKTOP,
    val beforeFit: Pair<Int, Int>? = null,
    val automaticFit: Boolean = false,
    val inputMode: TerminalInputMode = TerminalInputMode.COMPOSER,
    val attaching: Boolean = true,
    val uploadingAttachment: Boolean = false,
) {
    val key: String get() = sessionKey(hostId, sessionId)

    fun matches(host: String, session: String, runtime: String) =
        hostId == host && sessionId == session && runtimeId == runtime

    fun withDisplayMode(mode: TerminalDisplayMode, automatic: Boolean = false) = copy(
        displayMode = mode,
        beforeFit = if (mode == TerminalDisplayMode.MOBILE_FIT) beforeFit ?: (cols to rows) else null,
        automaticFit = mode == TerminalDisplayMode.MOBILE_FIT && automatic,
    )

    fun withSnapshot(snapshot: MobileTerminalSnapshot, readOnly: Boolean): ActiveTerminalState {
        val next = copy(
            cols = snapshot.cols.toInt(),
            rows = snapshot.rows.toInt(),
            exited = snapshot.exited,
            controlledBy = snapshot.controlledBy,
            attaching = false,
        )
        return when {
            // Choose a default only on first attach. Resuming must respect the user's mode.
            attaching && !readOnly && !next.exited && next.controlledBy == MobileResizeController.UNCONTROLLED ->
                next.withDisplayMode(TerminalDisplayMode.MOBILE_FIT, automatic = true)
            displayMode == TerminalDisplayMode.MOBILE_FIT &&
                (readOnly || next.exited || next.controlledBy == MobileResizeController.REMOTE_DESKTOP ||
                    (automaticFit && next.controlledBy == MobileResizeController.DESKTOP)) ->
                next.withDisplayMode(TerminalDisplayMode.FOLLOW_DESKTOP)
            else -> next
        }
    }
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
    private val createClient: (MobileClientConfig, MobileEventListener) -> MobileClient = { config, events ->
        GatewayTrust.initialize(context.applicationContext)
        MobileClient(config, events)
    },
) {

    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val gatewayLock = Mutex()
    private val terminalIO = Dispatchers.IO.limitedParallelism(1)
    private val terminalInput = TerminalInputQueue(scope)

    @Volatile
    private var client: MobileClient? = null

    @Volatile
    private var listener: ClientEvents? = null

    private val _storageFailed = MutableStateFlow(false)
    val storageFailed = _storageFailed.asStateFlow()
    private var loaded = false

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
        onMouseBytes = { bytes ->
            val active = _activeTerminal.value ?: return@RemoteTerminalBridge
            val current = client ?: return@RemoteTerminalBridge
            if (!isReadOnlyDevice() && _connectionState.value is ConnectionState.Online &&
                !active.attaching && !active.exited
            ) {
                scope.launch(Dispatchers.Main.immediate) {
                    terminalInput.write(current, active.hostId, active.sessionId, active.runtimeId, bytes)
                }
            }
        },
        onCopyToClipboard = { text ->
            copyTextToAndroidClipboard(text)
            _toastMessages.tryEmit("Copied terminal selection to clipboard")
        },
    )

    init {
        _preferences.value = storage.loadPreferences()
        if (!_preferences.value.biometricLockEnabled) loadGateways()
    }

    // A serial dispatcher alone permits another replacement during the main-thread handoff.
    private fun launchGateway(block: suspend () -> Unit) {
        scope.launch(Dispatchers.Main.immediate) {
            gatewayLock.withLock { withContext(Dispatchers.IO) { block() } }
        }
    }

    fun loadGateways(reset: Boolean = false) {
        launchGateway {
            if (loaded && !_storageFailed.value) return@launchGateway
            try {
                if (reset) storage.resetGateways()
                val saved = storage.loadGateways()
                _storageFailed.value = false
                loaded = true
                activateGateways(saved)
            } catch (_: Exception) {
                _storageFailed.value = true
            }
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
        launchGateway { client?.notifyNetworkChanged() }
    }

    fun resumeAttachedTerminals() {
        val current = client ?: return
        val active = _activeTerminal.value ?: return
        if (active.attaching || active.exited) return
        scope.launch(terminalIO) {
            if (current !== client ||
                _activeTerminal.value?.matches(active.hostId, active.sessionId, active.runtimeId) != true
            ) return@launch
            runCatching { current.resumeAttachedTerminals() }
                .onFailure { err -> Log.d(TAG, "resumeAttachedTerminals skipped: ${err.message}") }
        }
    }

    fun reconnectActiveGateway() {
        launchGateway {
            val current = client
            if (current == null) {
                activateGateways(_gateways.value)
            } else {
                runCatching { current.connect() }
                    .onFailure { emitError("Reconnect failed: ${formatException(it)}") }
            }
        }
    }

    fun switchGateway(gatewayId: String) = changeGateways { storage.setActiveGateway(gatewayId) }

    fun removeGateway(gatewayId: String) = changeGateways { storage.removeGateway(gatewayId) }

    private fun changeGateways(change: () -> List<PairedGateway>) {
        launchGateway {
            val updated = try {
                change()
            } catch (_: Exception) {
                _storageFailed.value = true
                return@launchGateway
            }
            activateGateways(updated)
        }
    }

    suspend fun pairManual(
        gatewayUrl: String,
        secret: String,
        deviceName: String,
    ): Result<PairedGateway> = withContext(Dispatchers.IO) {
        runCatching {
            GatewayTrust.initialize(appContext)
            val result = pairGateway(gatewayUrl.trim(), secret.trim(), deviceName.trim())
            withContext(NonCancellable) { gatewayLock.withLock { persistAndConnectPairResult(result) } }
        }
    }

    private suspend fun persistAndConnectPairResult(result: PairResult): PairedGateway {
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
        activateGateways(updated)
        _toastMessages.tryEmit("Paired with ${paired.displayHost}")
        return paired
    }

    @VisibleForTesting(otherwise = VisibleForTesting.PRIVATE)
    internal suspend fun activateGateways(saved: List<PairedGateway>) {
        val gateway = saved.firstOrNull { it.active }
        val previous = client
        if (previous != null && gateway == _activeGateway.value) {
            applyGateways(saved)
            return
        }
        withContext(Dispatchers.Main.immediate) {
            listener = null
            client = null
            val old = _activeGateway.value
            if (gateway == null || old?.gatewayId != gateway.gatewayId || old.deviceId != gateway.deviceId) {
                _composerDrafts.value = emptyMap()
            }
            applyGateways(saved)
            _connectionState.value = ConnectionState.Disconnected
            _helloInfo.value = null
            _hosts.value = emptyList()
            _sessions.value = emptyList()
            _activeTerminal.value = null
            terminalBridge.clear()
        }
        previous?.let {
            runCatching { it.disconnect() }
            it.close()
        }
        if (gateway == null) return

        try {
            val events = ClientEvents()
            val config = MobileClientConfig(
                gatewayUrl = gateway.gatewayUrl,
                token = gateway.token,
                deviceId = gateway.deviceId,
                appVersion = BuildConfig.VERSION_NAME,
            )
            val created = createClient(config, events)
            listener = events
            client = created
            created.connect()
        } catch (err: Exception) {
            listener = null
            client?.close()
            client = null
            emitError("Connection error: ${formatException(err)}")
        }
    }

    @MainThread
    private suspend fun <T> request(error: String?, call: (MobileClient) -> T): Result<T> {
        val current = client ?: return Result.failure(IllegalStateException("No gateway connected"))
        val result = runCatching {
            withContext(Dispatchers.IO) {
                check(client === current) { "Gateway changed" }
                call(current)
            }
        }
        if (client !== current) return Result.failure(IllegalStateException("Gateway changed"))
        return result.onFailure { if (error != null) emitError("$error: ${formatException(it)}") }
    }

    suspend fun agent(hostId: String, action: org.json.JSONObject): org.json.JSONObject =
        request(null) { org.json.JSONObject(it.agentRequest(hostId, action.toString())) }.getOrThrow()

    suspend fun stageChatAttachment(hostId: String, name: String, bytes: ByteArray): String =
        request(null) { requireNotNull(it.stageTerminalAttachment(hostId, name, bytes).stagedPath) }
            .getOrThrow()

    @MainThread
    suspend fun refreshHostsAndSessions(): Result<Unit> =
        request("Refresh failed") { it.listHosts() to it.listSessions(null) }.map { (hosts, sessions) ->
            _hosts.value = hosts
            _sessions.value = sessions
        }

    @MainThread
    suspend fun reconnectHost(hostId: String): Result<Unit> =
        request("Reconnect host failed") { it.reconnectHost(hostId) }
            .onSuccess { _toastMessages.tryEmit("Reconnecting host...") }

    @MainThread
    suspend fun openTerminal(
        projectId: String,
        cols: Int = RemoteTerminalBridge.DEFAULT_COLS,
        rows: Int = RemoteTerminalBridge.DEFAULT_ROWS,
    ): Result<MobileOpenedTerminal> {
        if (isReadOnlyDevice()) return rejected("Read-only device cannot open new terminals")
        return request("Open terminal failed") {
            it.openTerminal(
                projectId = projectId,
                cols = cols.coerceIn(16, 512).toUShort(),
                rows = rows.coerceIn(6, 256).toUShort(),
            )
        }.onSuccess { it.session?.let(::upsertSessionSummary) }
    }

    private fun <T> rejected(message: String): Result<T> {
        emitError(message)
        return Result.failure(IllegalStateException(message))
    }

    suspend fun attachToSession(
        hostId: String,
        sessionId: String,
        runtimeId: String,
    ): Result<MobileTerminalSnapshot> = withContext(Dispatchers.Main.immediate) {
        val current = client
            ?: return@withContext Result.failure(IllegalStateException("No gateway connected"))
        val previous = _activeTerminal.value
        val summary = _sessions.value.firstOrNull {
            it.hostId == hostId && it.sessionId == sessionId
        }
        terminalBridge.clear()
        val attaching = ActiveTerminalState(
            hostId = hostId,
            sessionId = sessionId,
            runtimeId = runtimeId,
            exited = summary?.exited ?: false,
        )
        _activeTerminal.value = attaching
        if (summary?.needsAttention == true) {
            scope.launch { runCatching { current.ackSessionAttention(hostId, sessionId) } }
        }

        runCatching {
            withContext(terminalIO) {
                if (previous != null && !previous.matches(hostId, sessionId, runtimeId)) {
                    runCatching { current.detachTerminal(previous.hostId, previous.sessionId) }
                }
                // Only the ordered listener can apply the snapshot relative to live output.
                current.attachTerminal(hostId, sessionId, runtimeId, null)
            }
        }.onFailure { err ->
            if (current === client && _activeTerminal.value === attaching) {
                _activeTerminal.value = null
                emitError("Attach failed: ${formatException(err)}")
            }
        }
    }

    fun detachActiveTerminal() {
        val active = _activeTerminal.value ?: return
        _activeTerminal.value = null
        val current = client ?: return
        scope.launch(terminalIO) {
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
        val active = _activeTerminal.value ?: return
        if (active.displayMode == mode || active.attaching) return
        _activeTerminal.value = active.withDisplayMode(mode)
        if (mode != TerminalDisplayMode.MOBILE_FIT) {
            active.beforeFit?.let { (cols, rows) ->
                scope.launch(Dispatchers.Main.immediate) {
                    resizeActiveTerminal(cols, rows, fit = false)
                }
            }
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
    @MainThread
    suspend fun sendComposerMessage(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        text: String,
        bracketedPaste: Boolean = true,
    ): Result<Unit> {
        if (isReadOnlyDevice()) return rejected("Read-only device cannot send terminal input")
        if (_connectionState.value !is ConnectionState.Online) {
            return rejected("Connection unavailable — draft preserved")
        }
        return sendInput("Send failed (draft preserved)", reportDropped = true) {
            terminalInput.sendMessage(it, hostId, sessionId, runtimeId, text, bracketedPaste)
        }.onSuccess {
            val key = sessionKey(hostId, sessionId)
            _composerDrafts.update { drafts ->
                if (drafts[key] == text) drafts - key else drafts
            }
        }
    }

    @MainThread
    suspend fun writeTerminalBytes(
        hostId: String,
        sessionId: String,
        runtimeId: String,
        bytes: ByteArray,
    ): Result<Unit> {
        if (isReadOnlyDevice()) return rejected("Read-only device cannot send terminal input")
        if (_connectionState.value !is ConnectionState.Online) return rejected("Reconnecting — input paused")
        // One failure drops every key typed after it; report it once.
        return sendInput("Input not sent", reportDropped = false) {
            terminalInput.write(it, hostId, sessionId, runtimeId, bytes)
        }
    }

    @MainThread
    private suspend fun sendInput(
        error: String,
        reportDropped: Boolean,
        send: suspend (MobileClient) -> Result<Unit>,
    ): Result<Unit> {
        val current = client ?: return Result.failure(IllegalStateException("No gateway connected"))
        val result = send(current)
        if (client !== current) return Result.failure(IllegalStateException("Gateway changed"))
        return result.onFailure {
            if (reportDropped || it !is InputDroppedException) emitError("$error: ${formatException(it)}")
        }
    }

    suspend fun resizeActiveTerminal(
        cols: Int,
        rows: Int,
        fit: Boolean,
    ): Result<Unit> {
        val active = _activeTerminal.value
            ?: return Result.failure(IllegalStateException("No active terminal"))
        if (isReadOnlyDevice()) {
            return Result.failure(IllegalStateException("Read-only device cannot resize PTY"))
        }
        if (active.controlledBy == MobileResizeController.REMOTE_DESKTOP) {
            emitError("Dimensions are controlled by the remote desktop")
            return Result.failure(IllegalStateException("Remote desktop controls dimensions"))
        }
        val current = client
            ?: return Result.failure(IllegalStateException("No gateway connected"))

        return runCatching {
            withContext(terminalIO) {
                val latest = _activeTerminal.value
                if (current !== client || latest?.matches(active.hostId, active.sessionId, active.runtimeId) != true ||
                    latest.exited || latest.controlledBy == MobileResizeController.REMOTE_DESKTOP ||
                    fit != (latest.displayMode == TerminalDisplayMode.MOBILE_FIT)
                ) return@withContext
                // An Ack may mean the desktop retained control. Only the subsequent
                // TerminalResized event describes the accepted dimensions.
                current.resizeTerminal(
                    active.hostId,
                    active.sessionId,
                    active.runtimeId,
                    cols.coerceIn(2, if (fit) RemoteTerminalBridge.MAX_COLS else 4000).toUShort(),
                    rows.coerceIn(1, if (fit) RemoteTerminalBridge.MAX_ROWS else 2000).toUShort(),
                    // A desktop may have started viewing since the snapshot.
                    takeover = fit && !latest.automaticFit,
                )
            }
        }.onFailure { err ->
            emitError("Resize failed: ${formatException(err)}")
        }
    }

    @MainThread
    suspend fun closeTerminal(
        hostId: String,
        sessionId: String,
        runtimeId: String,
    ): Result<Unit> {
        if (isReadOnlyDevice()) return rejected("Read-only device cannot close terminals")
        return request("Close terminal failed") {
            it.closeTerminal(hostId, sessionId, runtimeId)
        }.onSuccess {
            _sessions.update { list ->
                list.filterNot { it.hostId == hostId && it.sessionId == sessionId && it.runtimeId == runtimeId }
            }
            _toastMessages.tryEmit("Closed CLI terminal")
        }
    }

    fun reportImageError() = emitError("Cannot prepare this image. Try a smaller image or another format.")

    @MainThread
    suspend fun stageAttachmentIntoComposer(
        hostId: String,
        sessionId: String,
        fileName: String,
        bytes: ByteArray,
    ): Result<MobileStagedAttachment> {
        if (isReadOnlyDevice()) return rejected("Read-only device cannot upload attachments")
        val active = _activeTerminal.value
        if (active == null || active.hostId != hostId || active.sessionId != sessionId ||
            active.exited || active.uploadingAttachment
        ) return rejected("Cannot upload to this session")

        val current = client
        _activeTerminal.value = active.copy(uploadingAttachment = true)
        try {
            return request("Upload failed") {
                it.stageTerminalAttachment(hostId, fileName, bytes)
            }.onSuccess { staged ->
                val stagedPath = staged.stagedPath
                if (!stagedPath.isNullOrBlank()) {
                    val existing = _composerDrafts.value[active.key].orEmpty()
                    val separator = if (existing.isEmpty() || existing.last().isWhitespace()) "" else " "
                    updateComposerDraft(hostId, sessionId, "$existing$separator$stagedPath ")
                    _toastMessages.tryEmit("Image staged: $stagedPath")
                } else {
                    _toastMessages.tryEmit("Image uploaded")
                }
            }
        } finally {
            val latest = _activeTerminal.value
            if (client === current && latest?.matches(hostId, sessionId, active.runtimeId) == true) {
                _activeTerminal.value = latest.copy(uploadingAttachment = false)
            }
        }
    }

    fun updatePreferences(transform: (AppPreferences) -> AppPreferences) {
        val next = transform(_preferences.value)
        _preferences.value = next
        storage.savePreferences(next)
    }

    private inner class ClientEvents : MobileEventListener {
        private fun dispatch(block: () -> Unit) {
            // UniFFI drains a FIFO on waku-mobile-events. Check identity after the
            // handoff too: the user may have switched gateways while queued.
            scope.launch(Dispatchers.Main.immediate) {
                if (listener === this@ClientEvents) block()
            }
        }

        override fun onConnectionStateChanged(state: ConnectionState) = dispatch {
            _connectionState.value = state
            if (state is ConnectionState.Online) {
                val current = client
                scope.launch(Dispatchers.Main.immediate) { if (current === client) refreshHostsAndSessions() }
            }
        }

        override fun onHello(info: GatewayHelloInfo) = dispatch {
            _helloInfo.value = info
            launchGateway {
                if (listener !== this@ClientEvents) return@launchGateway
                try {
                    applyGateways(storage.updateGatewayMetadata(
                        info.gatewayId, info.deviceName, info.permissionTier.name, info.protocolVersion.toInt(),
                    ))
                } catch (_: Exception) {
                    _storageFailed.value = true
                }
            }
        }

        override fun onHostsUpdated(hosts: List<MobileHostSummary>) = dispatch {
            _hosts.value = hosts
        }

        override fun onHostStateChanged(hostId: String, state: MobileHostConnectionState) = dispatch {
            _hosts.update { list ->
                list.map { host ->
                    if (host.id == hostId) host.copy(state = state) else host
                }
            }
            if (state == MobileHostConnectionState.CONNECTED && _activeTerminal.value?.hostId == hostId) {
                resumeAttachedTerminals()
            }
        }

        override fun onSessionsUpdated(sessions: List<MobileSessionSummary>) = dispatch {
            _sessions.value = sessions
        }

        override fun onSessionUpdated(session: MobileSessionSummary) = dispatch {
            upsertSessionSummary(session)
        }

        override fun onSessionRemoved(hostId: String, sessionId: String) = dispatch {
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
        ) = dispatch {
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

        override fun onTerminalSnapshot(snapshot: MobileTerminalSnapshot) = dispatch {
            applySnapshotIfActive(snapshot)
        }

        override fun onTerminalOutput(
            hostId: String,
            sessionId: String,
            runtimeId: String,
            offset: ULong,
            data: ByteArray,
        ) = dispatch {
            val active = _activeTerminal.value ?: return@dispatch
            if (!active.matches(hostId, sessionId, runtimeId)) return@dispatch
            terminalBridge.appendOutput(data)
        }

        override fun onTerminalResized(
            hostId: String,
            sessionId: String,
            cols: UShort,
            rows: UShort,
            controlledBy: MobileResizeController,
        ) = dispatch {
            val active = _activeTerminal.value ?: return@dispatch
            if (active.hostId != hostId || active.sessionId != sessionId) return@dispatch
            val intCols = cols.toInt()
            val intRows = rows.toInt()
            terminalBridge.resize(intCols, intRows)
            _activeTerminal.update { current ->
                if (current != null && current.hostId == hostId && current.sessionId == sessionId) {
                    val resized = current.copy(cols = intCols, rows = intRows, controlledBy = controlledBy)
                    if (controlledBy != MobileResizeController.MOBILE &&
                        current.displayMode == TerminalDisplayMode.MOBILE_FIT
                    ) {
                        resized.withDisplayMode(TerminalDisplayMode.FOLLOW_DESKTOP)
                    } else resized
                } else {
                    current
                }
            }
        }

        override fun onTerminalExited(hostId: String, sessionId: String, runtimeId: String) = dispatch {
            _activeTerminal.update { current ->
                if (current?.matches(hostId, sessionId, runtimeId) == true) {
                    current.copy(exited = true)
                } else {
                    current
                }
            }
            _sessions.update { list ->
                list.map { s ->
                    if (s.hostId == hostId && s.sessionId == sessionId && s.runtimeId == runtimeId) {
                        s.copy(exited = true)
                    } else s
                }
            }
        }

        override fun onError(message: String) = dispatch {
            emitError(message)
        }
    }

    private fun applySnapshotIfActive(snapshot: MobileTerminalSnapshot) {
        val active = _activeTerminal.value ?: return
        if (!active.matches(snapshot.hostId, snapshot.sessionId, snapshot.runtimeId)) return
        val cols = snapshot.cols.toInt()
        val rows = snapshot.rows.toInt()
        terminalBridge.applySnapshot(snapshot.reset, cols, rows, snapshot.data)
        _activeTerminal.value = active.withSnapshot(snapshot, isReadOnlyDevice())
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
                is MobileException.InvalidPairingUri -> err.detail
                is MobileException.InsecureUrl -> err.detail
                is MobileException.InvalidArgument -> err.detail
                is MobileException.PairingRejected ->
                    "Pairing rejected (HTTP ${err.statusCode}): ${err.detail}"
                is MobileException.Network -> err.detail
                is MobileException.NotConnected -> err.detail
                is MobileException.SendFailed -> err.detail
                is MobileException.Protocol -> err.detail
                is MobileException.Rpc ->
                    err.code?.takeIf { it.isNotBlank() }?.let { "[$it] ${err.detail}" } ?: err.detail
                is MobileException.Timeout -> err.detail
                is MobileException.AttachmentTooLarge ->
                    "Attachment too large (${err.sizeBytes} bytes > max ${err.maxBytes} bytes)"
                else -> err.message ?: err.javaClass.simpleName
            }
        }
    }
}
