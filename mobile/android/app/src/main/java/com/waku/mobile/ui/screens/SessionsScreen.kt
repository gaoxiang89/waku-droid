package com.waku.mobile.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.NotificationsActive
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.waku.mobile.data.HostFilter
import com.waku.mobile.data.PairedGateway
import com.waku.mobile.ui.AppViewModel
import com.waku.mobile.ui.theme.WakuStatusColors
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.GatewayHelloInfo
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobileHostKind
import uniffi.waku_mobile_core.MobileHostSummary
import uniffi.waku_mobile_core.MobilePermissionTier
import uniffi.waku_mobile_core.MobileSessionSummary

/**
 * Page 1 (Home): CLI Conversations list.
 *
 * Strictly CLI conversations (zero file tree, zero code editor, zero Git panels):
 * - Top connection status bar (Online / Reconnecting / AuthFailed / UpgradeRequired)
 * - Host filter pills (All / Local / WSL / SSH)
 * - Pinned Needs Attention cards (bell/notification/failed exit code)
 * - Grouped flat Host -> Project CLI session cards
 * - + FAB to open a new CLI terminal inside a registered project
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SessionsScreen(
    viewModel: AppViewModel,
    onOpenSession: (hostId: String, sessionId: String, runtimeId: String) -> Unit,
    onOpenSettings: () -> Unit,
    onOpenPairing: () -> Unit,
) {
    val activeGateway by viewModel.activeGateway.collectAsStateWithLifecycle()
    val connectionState by viewModel.connectionState.collectAsStateWithLifecycle()
    val helloInfo by viewModel.helloInfo.collectAsStateWithLifecycle()
    val hosts by viewModel.hosts.collectAsStateWithLifecycle()
    val sessions by viewModel.sessions.collectAsStateWithLifecycle()
    val hostFilter by viewModel.hostFilter.collectAsStateWithLifecycle()
    val isRefreshing by viewModel.isRefreshing.collectAsStateWithLifecycle()

    var showNewTerminalDialog by remember { mutableStateOf(false) }

    val isReadOnly = helloInfo?.permissionTier == MobilePermissionTier.READ_ONLY ||
        (helloInfo == null && activeGateway?.isReadOnly == true)

    val hostById = remember(hosts) { hosts.associateBy { it.id } }

    val filteredSessions = remember(sessions, hostById, hostFilter) {
        sessions.filter { session ->
            val kind = hostById[session.hostId]?.kind ?: MobileHostKind.UNKNOWN
            when (hostFilter) {
                HostFilter.ALL -> true
                HostFilter.LOCAL -> kind == MobileHostKind.LOCAL
                HostFilter.WSL -> kind == MobileHostKind.WSL
                HostFilter.SSH -> kind == MobileHostKind.SSH
            }
        }
    }

    val attentionSessions = remember(filteredSessions) {
        filteredSessions.filter { it.needsAttention || it.failedExitCode != null }
    }

    val groupedByHost = remember(filteredSessions, hostById) {
        filteredSessions.groupBy { it.hostId }
    }

    val canOpenTerminal = activeGateway != null &&
        connectionState is ConnectionState.Online &&
        !isReadOnly &&
        hosts.any { it.allowed && it.projects.isNotEmpty() }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(
                            text = "CLI Conversations",
                            style = MaterialTheme.typography.titleLarge,
                        )
                        activeGateway?.let { gw ->
                            Text(
                                text = gw.displayHost,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                },
                actions = {
                    if (activeGateway != null) {
                        IconButton(
                            onClick = { viewModel.refreshAll() },
                            enabled = !isRefreshing && connectionState is ConnectionState.Online,
                        ) {
                            Icon(Icons.Default.Refresh, contentDescription = "Refresh sessions")
                        }
                    }
                    IconButton(onClick = onOpenSettings) {
                        Icon(Icons.Default.Settings, contentDescription = "Connections and Settings")
                    }
                },
            )
        },
        floatingActionButton = {
            if (canOpenTerminal) {
                FloatingActionButton(
                    onClick = { showNewTerminalDialog = true },
                    containerColor = MaterialTheme.colorScheme.primary,
                    contentColor = MaterialTheme.colorScheme.onPrimary,
                ) {
                    Icon(Icons.Default.Add, contentDescription = "New CLI Terminal")
                }
            }
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
        ) {
            ConnectionStatusBanner(
                activeGateway = activeGateway,
                connectionState = connectionState,
                helloInfo = helloInfo,
                isReadOnly = isReadOnly,
                onReconnect = { viewModel.reconnectActiveGateway() },
                onPair = onOpenPairing,
            )

            if (activeGateway == null) {
                EmptyPairingPrompt(
                    onPairClick = onOpenPairing,
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                )
            } else {
                HostFilterBar(
                    selected = hostFilter,
                    onSelect = { viewModel.setHostFilter(it) },
                )

                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                    contentPadding = PaddingValues(
                        start = 12.dp,
                        end = 12.dp,
                        top = 6.dp,
                        bottom = 88.dp,
                    ),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (attentionSessions.isNotEmpty()) {
                        item(key = "header-attention") {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                modifier = Modifier.padding(top = 4.dp, bottom = 2.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Default.NotificationsActive,
                                    contentDescription = null,
                                    tint = WakuStatusColors.Attention,
                                    modifier = Modifier.size(18.dp),
                                )
                                Text(
                                    text = "Needs Attention (${attentionSessions.size})",
                                    style = MaterialTheme.typography.titleSmall,
                                    color = WakuStatusColors.Attention,
                                )
                            }
                        }

                        items(
                            items = attentionSessions,
                            key = { "attn-${it.hostId}-${it.sessionId}" },
                        ) { session ->
                            SessionCard(
                                session = session,
                                host = hostById[session.hostId],
                                isPinnedAttention = true,
                                onClick = {
                                    onOpenSession(
                                        session.hostId,
                                        session.sessionId,
                                        session.runtimeId,
                                    )
                                },
                            )
                        }

                        item(key = "divider-attention") {
                            HorizontalDivider(
                                modifier = Modifier.padding(vertical = 4.dp),
                                color = MaterialTheme.colorScheme.outlineVariant,
                            )
                        }
                    }

                    if (filteredSessions.isEmpty()) {
                        item(key = "empty-sessions") {
                            Surface(
                                shape = RoundedCornerShape(14.dp),
                                color = MaterialTheme.colorScheme.surfaceContainerLow,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(top = 24.dp),
                            ) {
                                Column(
                                    modifier = Modifier.padding(24.dp),
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Default.Terminal,
                                        contentDescription = null,
                                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                        modifier = Modifier.size(36.dp),
                                    )
                                    Text(
                                        text = if (connectionState is ConnectionState.Online) {
                                            "No active CLI sessions match this filter."
                                        } else {
                                            "Waiting for gateway connection..."
                                        },
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    } else {
                        groupedByHost.forEach { (hostId, hostSessions) ->
                            val hostSummary = hostById[hostId]
                            item(key = "host-hdr-$hostId") {
                                HostGroupHeader(
                                    hostId = hostId,
                                    host = hostSummary,
                                    sessionCount = hostSessions.size,
                                )
                            }

                            val byProject = hostSessions.groupBy {
                                it.projectName?.takeIf { name -> name.isNotBlank() } ?: "General"
                            }

                            byProject.forEach { (projectName, projectSessions) ->
                                item(key = "proj-hdr-$hostId-$projectName") {
                                    Text(
                                        text = projectName,
                                        style = MaterialTheme.typography.labelMedium,
                                        color = MaterialTheme.colorScheme.primary,
                                        modifier = Modifier.padding(start = 4.dp, top = 2.dp),
                                    )
                                }

                                items(
                                    items = projectSessions,
                                    key = { "sess-${it.hostId}-${it.sessionId}" },
                                ) { session ->
                                    SessionCard(
                                        session = session,
                                        host = hostSummary,
                                        isPinnedAttention = false,
                                        onClick = {
                                            onOpenSession(
                                                session.hostId,
                                                session.sessionId,
                                                session.runtimeId,
                                            )
                                        },
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showNewTerminalDialog) {
        NewTerminalDialog(
            hosts = hosts.filter { it.allowed && it.projects.isNotEmpty() },
            onDismiss = { showNewTerminalDialog = false },
            onConfirm = { projectId ->
                showNewTerminalDialog = false
                viewModel.openNewTerminal(projectId) { opened ->
                    onOpenSession(opened.hostId, opened.sessionId, opened.runtimeId)
                }
            },
        )
    }
}

@Composable
private fun ConnectionStatusBanner(
    activeGateway: PairedGateway?,
    connectionState: ConnectionState,
    helloInfo: GatewayHelloInfo?,
    isReadOnly: Boolean,
    onReconnect: () -> Unit,
    onPair: () -> Unit,
) {
    if (activeGateway == null) return

    val (dotColor, statusText, bgColor, actionLabel, onAction) = when (connectionState) {
        is ConnectionState.Online -> BannerMeta(
            dotColor = WakuStatusColors.Online,
            text = buildString {
                append("Online")
                helloInfo?.deviceName?.takeIf { it.isNotBlank() }?.let { append(" · $it") }
            },
            bgColor = MaterialTheme.colorScheme.surfaceContainer,
            actionLabel = null,
            action = null,
        )

        is ConnectionState.Connecting -> BannerMeta(
            dotColor = WakuStatusColors.Warning,
            text = "Connecting to ${activeGateway.displayHost}...",
            bgColor = MaterialTheme.colorScheme.surfaceContainer,
            actionLabel = null,
            action = null,
        )

        is ConnectionState.Authenticating -> BannerMeta(
            dotColor = WakuStatusColors.Warning,
            text = "Authenticating...",
            bgColor = MaterialTheme.colorScheme.surfaceContainer,
            actionLabel = null,
            action = null,
        )

        is ConnectionState.Reconnecting -> BannerMeta(
            dotColor = WakuStatusColors.Warning,
            text = "Reconnecting (attempt ${connectionState.attempt})...",
            bgColor = MaterialTheme.colorScheme.tertiaryContainer.copy(alpha = 0.45f),
            actionLabel = "Retry Now",
            action = onReconnect,
        )

        is ConnectionState.AuthFailed -> BannerMeta(
            dotColor = WakuStatusColors.Error,
            text = "Auth failed: ${connectionState.message}",
            bgColor = MaterialTheme.colorScheme.errorContainer,
            actionLabel = "Re-pair",
            action = onPair,
        )

        is ConnectionState.UpgradeRequired -> BannerMeta(
            dotColor = WakuStatusColors.Error,
            text = "Upgrade required: ${connectionState.message}",
            bgColor = MaterialTheme.colorScheme.errorContainer,
            actionLabel = null,
            action = null,
        )

        is ConnectionState.Disconnected -> BannerMeta(
            dotColor = WakuStatusColors.Exited,
            text = "Disconnected",
            bgColor = MaterialTheme.colorScheme.surfaceContainer,
            actionLabel = "Connect",
            action = onReconnect,
        )
    }

    Surface(
        color = bgColor,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(9.dp)
                    .clip(CircleShape)
                    .background(dotColor),
            )
            Text(
                text = statusText,
                style = MaterialTheme.typography.bodySmall,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (isReadOnly) {
                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = MaterialTheme.colorScheme.secondaryContainer,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Default.Visibility,
                            contentDescription = null,
                            modifier = Modifier.size(12.dp),
                        )
                        Text(
                            text = "Read-only",
                            style = MaterialTheme.typography.labelSmall,
                        )
                    }
                }
            }
            if (actionLabel != null && onAction != null) {
                TextButton(
                    onClick = onAction,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                ) {
                    Text(actionLabel, style = MaterialTheme.typography.labelMedium)
                }
            }
        }
    }
}

private data class BannerMeta(
    val dotColor: Color,
    val text: String,
    val bgColor: Color,
    val actionLabel: String?,
    val action: (() -> Unit)?,
)

@Composable
private fun HostFilterBar(
    selected: HostFilter,
    onSelect: (HostFilter) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 12.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        HostFilter.entries.forEach { filter ->
            FilterChip(
                selected = selected == filter,
                onClick = { onSelect(filter) },
                label = { Text(filter.label) },
            )
        }
    }
}

@Composable
private fun HostGroupHeader(
    hostId: String,
    host: MobileHostSummary?,
    sessionCount: Int,
) {
    val kindLabel = when (host?.kind) {
        MobileHostKind.LOCAL -> "Local"
        MobileHostKind.WSL -> "WSL"
        MobileHostKind.SSH -> "SSH"
        else -> "Host"
    }
    val stateColor = when (host?.state) {
        MobileHostConnectionState.CONNECTED -> WakuStatusColors.Online
        MobileHostConnectionState.CONNECTING,
        MobileHostConnectionState.RECONNECTING,
        -> WakuStatusColors.Warning
        MobileHostConnectionState.ERROR -> WakuStatusColors.Error
        else -> WakuStatusColors.Exited
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 8.dp, bottom = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(
            imageVector = Icons.Default.Computer,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.size(16.dp),
        )
        Text(
            text = host?.name ?: hostId,
            style = MaterialTheme.typography.titleSmall,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        Surface(
            shape = RoundedCornerShape(6.dp),
            color = MaterialTheme.colorScheme.surfaceContainerHigh,
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .clip(CircleShape)
                        .background(stateColor),
                )
                Text(
                    text = "$kindLabel · $sessionCount",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

@Composable
private fun SessionCard(
    session: MobileSessionSummary,
    host: MobileHostSummary?,
    isPinnedAttention: Boolean,
    onClick: () -> Unit,
) {
    val displayTitle = session.title?.takeIf { it.isNotBlank() } ?: session.cwdDisplay
    val statusColor = when {
        session.failedExitCode != null -> WakuStatusColors.Error
        session.needsAttention -> WakuStatusColors.Attention
        session.exited -> WakuStatusColors.Exited
        else -> WakuStatusColors.Online
    }

    val borderStroke = when {
        isPinnedAttention && session.failedExitCode != null ->
            BorderStroke(1.dp, WakuStatusColors.Error.copy(alpha = 0.65f))
        isPinnedAttention ->
            BorderStroke(1.dp, WakuStatusColors.Attention.copy(alpha = 0.65f))
        else ->
            BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)
    }

    Surface(
        shape = RoundedCornerShape(12.dp),
        color = if (isPinnedAttention) {
            MaterialTheme.colorScheme.surfaceContainerHigh
        } else {
            MaterialTheme.colorScheme.surfaceContainer
        },
        border = borderStroke,
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Box(
                    modifier = Modifier
                        .size(9.dp)
                        .clip(CircleShape)
                        .background(statusColor),
                )
                Text(
                    text = displayTitle,
                    style = MaterialTheme.typography.titleSmall.copy(fontWeight = FontWeight.SemiBold),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                session.groupLabel?.takeIf { it.isNotBlank() }?.let { group ->
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = MaterialTheme.colorScheme.surfaceContainerHighest,
                    ) {
                        Text(
                            text = group,
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                        )
                    }
                }
            }

            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                if (isPinnedAttention) {
                    val hostLabel = host?.name ?: session.hostId
                    val projLabel = session.projectName?.let { " / $it" }.orEmpty()
                    Text(
                        text = "$hostLabel$projLabel",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                } else {
                    Text(
                        text = session.cwdDisplay,
                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                }

                Spacer(modifier = Modifier.weight(1f))

                if (session.desktopViewing) {
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.5f),
                    ) {
                        Text(
                            text = "Desktop",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onPrimaryContainer,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                        )
                    }
                }

                session.failedExitCode?.let { code ->
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = MaterialTheme.colorScheme.errorContainer,
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Default.ErrorOutline,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.onErrorContainer,
                                modifier = Modifier.size(12.dp),
                            )
                            Text(
                                text = "Exit $code",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onErrorContainer,
                            )
                        }
                    }
                }

                if (session.exited && session.failedExitCode == null) {
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = MaterialTheme.colorScheme.surfaceContainerHighest,
                    ) {
                        Text(
                            text = "Exited",
                            style = MaterialTheme.typography.labelSmall,
                            color = WakuStatusColors.Exited,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                        )
                    }
                }
            }

            session.lastOutputPreview?.takeIf { it.isNotBlank() }?.let { preview ->
                Surface(
                    shape = RoundedCornerShape(8.dp),
                    color = MaterialTheme.colorScheme.surfaceContainerLowest,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(
                        text = preview.trim(),
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = FontFamily.Monospace,
                        ),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun EmptyPairingPrompt(
    onPairClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier.padding(32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(
            imageVector = Icons.Default.QrCodeScanner,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.primary,
            modifier = Modifier.size(64.dp),
        )
        Spacer(modifier = Modifier.height(16.dp))
        Text(
            text = "Connect to Your Desktop Narel Gateway",
            style = MaterialTheme.typography.titleMedium,
        )
        Spacer(modifier = Modifier.height(8.dp))
        Text(
            text = "Scan the one-time pairing QR code in Narel Desktop Settings to view and interact with your Local, WSL, and SSH CLI sessions over HTTPS/WSS.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(modifier = Modifier.height(20.dp))
        Button(onClick = onPairClick) {
            Icon(
                imageVector = Icons.Default.QrCodeScanner,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
            )
            Spacer(modifier = Modifier.width(8.dp))
            Text("Pair Desktop Gateway")
        }
    }
}

@Composable
private fun NewTerminalDialog(
    hosts: List<MobileHostSummary>,
    onDismiss: () -> Unit,
    onConfirm: (projectId: String) -> Unit,
) {
    var selectedHostId by remember(hosts) { mutableStateOf(hosts.firstOrNull()?.id) }
    val selectedHost = hosts.firstOrNull { it.id == selectedHostId } ?: hosts.firstOrNull()
    var selectedProjectId by remember(selectedHost) {
        mutableStateOf(selectedHost?.projects?.firstOrNull()?.id)
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("New CLI Terminal") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    text = "Select Host",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.primary,
                )
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    hosts.forEach { host ->
                        FilterChip(
                            selected = host.id == selectedHost?.id,
                            onClick = {
                                selectedHostId = host.id
                                selectedProjectId = host.projects.firstOrNull()?.id
                            },
                            label = { Text(host.name) },
                        )
                    }
                }

                Text(
                    text = "Select Project",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.primary,
                )
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    selectedHost?.projects.orEmpty().forEach { project ->
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable { selectedProjectId = project.id }
                                .padding(vertical = 4.dp),
                        ) {
                            RadioButton(
                                selected = project.id == selectedProjectId,
                                onClick = { selectedProjectId = project.id },
                            )
                            Spacer(modifier = Modifier.width(6.dp))
                            Text(
                                text = project.name,
                                style = MaterialTheme.typography.bodyMedium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        },
        confirmButton = {
            Button(
                onClick = { selectedProjectId?.let(onConfirm) },
                enabled = selectedProjectId != null,
            ) {
                Text("Open")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        },
    )
}
