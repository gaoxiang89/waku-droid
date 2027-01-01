package com.waku.mobile.ui.screens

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
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.waku.mobile.data.HostFilter
import com.waku.mobile.data.PairedGateway
import com.waku.mobile.ui.AppViewModel
import com.waku.mobile.ui.resolveSessionDisplayMeta
import com.waku.mobile.ui.theme.WakuMonoFontFamily
import com.waku.mobile.ui.theme.WakuStatusColors
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.GatewayHelloInfo
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobileHostKind
import uniffi.waku_mobile_core.MobileHostSummary
import uniffi.waku_mobile_core.MobilePermissionTier
import uniffi.waku_mobile_core.MobileSessionSummary

/**
 * Page 1 (Home): CLI Conversations list — clean Obsidian borderless cards with pull-to-refresh,
 * inline top-bar connection dot (only shows alert banner when offline/degraded),
 * cleaned session titles, and live JetBrains Mono output previews.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SessionsScreen(
    viewModel: AppViewModel,
    onChat: (String, String) -> Unit,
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

    val supportsChats = !isReadOnly && helloInfo?.capabilities?.contains("agent_chat_v1") == true
    var showTerminals by androidx.compose.runtime.saveable.rememberSaveable(activeGateway?.deviceId) {
        mutableStateOf(false)
    }
    val chats = supportsChats && !showTerminals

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

    val groupedByHost = remember(filteredSessions) {
        filteredSessions.groupBy { it.hostId }
    }

    val availableHostKinds = remember(hosts) {
        hosts.map { it.kind }.distinct()
    }

    val canOpenTerminal = activeGateway != null &&
        connectionState is ConnectionState.Online &&
        !isReadOnly &&
        hosts.any { it.allowed && it.projects.isNotEmpty() }

    val statusDotColor = when (connectionState) {
        is ConnectionState.Online -> WakuStatusColors.Online
        is ConnectionState.Connecting,
        is ConnectionState.Authenticating,
        is ConnectionState.Reconnecting,
        -> WakuStatusColors.Warning
        is ConnectionState.AuthFailed,
        is ConnectionState.UpgradeRequired,
        -> WakuStatusColors.Error
        is ConnectionState.Disconnected -> WakuStatusColors.Exited
    }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = MaterialTheme.colorScheme.background,
                    titleContentColor = MaterialTheme.colorScheme.onBackground,
                ),
                title = {
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = if (chats) "对话" else "Narel",
                                style = MaterialTheme.typography.titleLarge,
                            )
                            if (activeGateway != null) {
                                Box(
                                    modifier = Modifier
                                        .size(8.dp)
                                        .clip(CircleShape)
                                        .background(statusDotColor),
                                )
                            }
                            if (isReadOnly && activeGateway != null) {
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = MaterialTheme.colorScheme.secondaryContainer,
                                ) {
                                    Row(
                                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                                    ) {
                                        Icon(
                                            imageVector = Icons.Rounded.Visibility,
                                            contentDescription = null,
                                            modifier = Modifier.size(11.dp),
                                        )
                                        Text("只读", fontSize = 10.sp)
                                    }
                                }
                            }
                        }
                        activeGateway?.let { gw ->
                            val sub = buildString {
                                append(gw.displayHost)
                                helloInfo?.deviceName?.takeIf { it.isNotBlank() }?.let { append(" · $it") }
                            }
                            Text(
                                text = sub,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                },
                actions = {
                    if (supportsChats) {
                        if (chats) {
                            IconButton(onClick = { showTerminals = true }) {
                                Icon(Icons.Rounded.Terminal, contentDescription = "打开终端列表")
                            }
                        } else {
                            TextButton(onClick = { showTerminals = false }) { Text("对话") }
                        }
                    }
                    IconButton(onClick = onOpenSettings) {
                        Icon(
                            imageVector = Icons.Rounded.Settings,
                            contentDescription = "连接与设置",
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
            )
        },
        floatingActionButton = {
            if (canOpenTerminal) {
                FloatingActionButton(
                    onClick = { if (chats) onChat("", "") else showNewTerminalDialog = true },
                    shape = RoundedCornerShape(16.dp),
                    containerColor = MaterialTheme.colorScheme.primary,
                    contentColor = MaterialTheme.colorScheme.onPrimary,
                ) {
                    Icon(Icons.Rounded.Add, contentDescription = if (chats) "新建对话" else "新建终端")
                }
            }
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
        ) {
            // Only show banner when gateway is NOT smoothly Online (keeps healthy UI ultra-clean)
            if (activeGateway != null && connectionState !is ConnectionState.Online) {
                ConnectionAlertBanner(
                    activeGateway = activeGateway!!,
                    connectionState = connectionState,
                    onReconnect = { viewModel.reconnectActiveGateway() },
                    onPair = onOpenPairing,
                )
            }

            if (activeGateway == null) {
                EmptyPairingPrompt(
                    onPairClick = onOpenPairing,
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                )
            } else {
                if (availableHostKinds.size > 1 || hostFilter != HostFilter.ALL) {
                    HostFilterStrip(
                        selected = hostFilter,
                        onSelect = { viewModel.setHostFilter(it) },
                    )
                }

                PullToRefreshBox(
                    isRefreshing = isRefreshing,
                    onRefresh = { viewModel.refreshAll() },
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                ) {
                    if (chats) {
                        ChatList(viewModel, hosts, hostFilter, isRefreshing, onChat)
                    } else LazyColumn(
                        modifier = Modifier.fillMaxSize(),
                        contentPadding = PaddingValues(
                            start = 14.dp,
                            end = 14.dp,
                            top = 4.dp,
                            bottom = 92.dp,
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
                                        imageVector = Icons.Rounded.NotificationsActive,
                                        contentDescription = null,
                                        tint = WakuStatusColors.Attention,
                                        modifier = Modifier.size(16.dp),
                                    )
                                    Text(
                                        text = "需要处理 (${attentionSessions.size})",
                                        style = MaterialTheme.typography.labelMedium,
                                        color = WakuStatusColors.Attention,
                                        fontWeight = FontWeight.SemiBold,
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
                        }

                        if (filteredSessions.isEmpty()) {
                            item(key = "empty-sessions") {
                                Surface(
                                    shape = RoundedCornerShape(16.dp),
                                    color = MaterialTheme.colorScheme.surfaceContainer,
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(top = 24.dp),
                                ) {
                                    Column(
                                        modifier = Modifier.padding(28.dp),
                                        horizontalAlignment = Alignment.CenterHorizontally,
                                        verticalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Icon(
                                            imageVector = Icons.Rounded.Terminal,
                                            contentDescription = null,
                                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                            modifier = Modifier.size(34.dp),
                                        )
                                        Text(
                                            text = if (connectionState is ConnectionState.Online) {
                                                "当前没有活跃的终端会话"
                                            } else {
                                                "正在连接桌面网关…"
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
                                    it.projectName?.takeIf { name -> name.isNotBlank() } ?: "通用"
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
private fun ConnectionAlertBanner(
    activeGateway: PairedGateway,
    connectionState: ConnectionState,
    onReconnect: () -> Unit,
    onPair: () -> Unit,
) {
    val (dotColor, statusText, bgColor, actionLabel, onAction) = when (connectionState) {
        is ConnectionState.Connecting -> BannerMeta(
            dotColor = WakuStatusColors.Warning,
            text = "正在连接 ${activeGateway.displayHost}…",
            bgColor = MaterialTheme.colorScheme.surfaceContainer,
            actionLabel = null,
            action = null,
        )
        is ConnectionState.Authenticating -> BannerMeta(
            dotColor = WakuStatusColors.Warning,
            text = "正在验证设备身份…",
            bgColor = MaterialTheme.colorScheme.surfaceContainer,
            actionLabel = null,
            action = null,
        )
        is ConnectionState.Reconnecting -> BannerMeta(
            dotColor = WakuStatusColors.Warning,
            text = "正在重连（第 ${connectionState.attempt} 次）…",
            bgColor = MaterialTheme.colorScheme.tertiaryContainer.copy(alpha = 0.55f),
            actionLabel = "立即重试",
            action = onReconnect,
        )
        is ConnectionState.AuthFailed -> BannerMeta(
            dotColor = WakuStatusColors.Error,
            text = "认证失败：${connectionState.message}",
            bgColor = MaterialTheme.colorScheme.errorContainer,
            actionLabel = "重新配对",
            action = onPair,
        )
        is ConnectionState.UpgradeRequired -> BannerMeta(
            dotColor = WakuStatusColors.Error,
            text = "需要升级客户端：${connectionState.message}",
            bgColor = MaterialTheme.colorScheme.errorContainer,
            actionLabel = null,
            action = null,
        )
        is ConnectionState.Disconnected -> BannerMeta(
            dotColor = WakuStatusColors.Exited,
            text = "已断开连接",
            bgColor = MaterialTheme.colorScheme.surfaceContainer,
            actionLabel = "重连",
            action = onReconnect,
        )
        is ConnectionState.Online -> return
    }

    Surface(
        shape = RoundedCornerShape(12.dp),
        color = bgColor,
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 14.dp, vertical = 4.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(8.dp)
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
private fun HostFilterStrip(
    selected: HostFilter,
    onSelect: (HostFilter) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 14.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        HostFilter.entries.forEach { filter ->
            val isSelected = selected == filter
            Surface(
                onClick = { onSelect(filter) },
                shape = RoundedCornerShape(20.dp),
                color = if (isSelected) {
                    MaterialTheme.colorScheme.primaryContainer
                } else {
                    MaterialTheme.colorScheme.surfaceContainer
                },
            ) {
                Text(
                    text = filter.label,
                    style = MaterialTheme.typography.labelMedium,
                    color = if (isSelected) {
                        MaterialTheme.colorScheme.onPrimaryContainer
                    } else {
                        MaterialTheme.colorScheme.onSurfaceVariant
                    },
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp),
                )
            }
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
            .padding(top = 10.dp, bottom = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(
            imageVector = Icons.Rounded.Computer,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.size(15.dp),
        )
        Text(
            text = host?.name ?: hostId,
            style = MaterialTheme.typography.titleSmall,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(6.dp)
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

@Composable
private fun SessionCard(
    session: MobileSessionSummary,
    host: MobileHostSummary?,
    isPinnedAttention: Boolean,
    onClick: () -> Unit,
) {
    val meta = remember(session) { resolveSessionDisplayMeta(session) }
    val statusColor = when {
        session.failedExitCode != null -> WakuStatusColors.Error
        session.needsAttention -> WakuStatusColors.Attention
        session.exited -> WakuStatusColors.Exited
        else -> WakuStatusColors.Online
    }

    val containerColor = when {
        isPinnedAttention && session.failedExitCode != null -> MaterialTheme.colorScheme.errorContainer.copy(alpha = 0.55f)
        isPinnedAttention -> MaterialTheme.colorScheme.tertiaryContainer.copy(alpha = 0.55f)
        else -> MaterialTheme.colorScheme.surfaceContainer
    }

    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(14.dp),
        color = containerColor,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Box(
                    modifier = Modifier
                        .size(8.dp)
                        .clip(CircleShape)
                        .background(statusColor),
                )
                Text(
                    text = meta.primaryTitle,
                    style = MaterialTheme.typography.titleMedium,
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
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.55f),
                    modifier = Modifier.size(18.dp),
                )
            }

            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                val metaLine = if (isPinnedAttention) {
                    val hostLabel = host?.name ?: session.hostId
                    val projLabel = session.projectName?.let { " · $it" }.orEmpty()
                    "$hostLabel$projLabel"
                } else {
                    buildString {
                        meta.processLabel?.let { append("$it · ") }
                        append(meta.compactCwd)
                    }
                }
                Text(
                    text = metaLine,
                    style = MaterialTheme.typography.bodySmall.copy(fontFamily = WakuMonoFontFamily),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )

                if (session.desktopViewing) {
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.7f),
                    ) {
                        Text(
                            text = "桌面查看中",
                            fontSize = 10.sp,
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
                                imageVector = Icons.Rounded.ErrorOutline,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.onErrorContainer,
                                modifier = Modifier.size(11.dp),
                            )
                            Text(
                                text = "退出 $code",
                                fontSize = 10.sp,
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
                            text = "已退出",
                            fontSize = 10.sp,
                            color = WakuStatusColors.Exited,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                        )
                    }
                }
            }

            session.lastOutputPreview?.takeIf { it.isNotBlank() }?.let { preview ->
                Surface(
                    shape = RoundedCornerShape(9.dp),
                    color = WakuStatusColors.TerminalBackground,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(
                        text = preview.trim(),
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = WakuMonoFontFamily,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                        ),
                        color = WakuStatusColors.TerminalForeground.copy(alpha = 0.8f),
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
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
        Surface(
            shape = RoundedCornerShape(22.dp),
            color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.45f),
            modifier = Modifier.size(76.dp),
        ) {
            Box(contentAlignment = Alignment.Center) {
                Icon(
                    imageVector = Icons.Rounded.QrCodeScanner,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.primary,
                    modifier = Modifier.size(38.dp),
                )
            }
        }
        Spacer(modifier = Modifier.height(20.dp))
        Text(
            text = "连接桌面端 Narel 网关",
            style = MaterialTheme.typography.titleLarge,
            textAlign = TextAlign.Center,
        )
        Spacer(modifier = Modifier.height(8.dp))
        Text(
            text = "扫描桌面端设置中的配对二维码，随时随地在手机上操控 Local、WSL 和 SSH 终端会话。",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        Spacer(modifier = Modifier.height(24.dp))
        Button(
            onClick = onPairClick,
            shape = RoundedCornerShape(14.dp),
            contentPadding = PaddingValues(horizontal = 24.dp, vertical = 12.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.QrCodeScanner,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
            )
            Spacer(modifier = Modifier.width(8.dp))
            Text("扫码配对电脑")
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
        title = { Text("新建终端") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(
                    text = "选择主机",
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
                        val selected = host.id == selectedHost?.id
                        Surface(
                            onClick = {
                                selectedHostId = host.id
                                selectedProjectId = host.projects.firstOrNull()?.id
                            },
                            shape = RoundedCornerShape(18.dp),
                            color = if (selected) {
                                MaterialTheme.colorScheme.primaryContainer
                            } else {
                                MaterialTheme.colorScheme.surfaceContainerHigh
                            },
                        ) {
                            Text(
                                text = host.name,
                                style = MaterialTheme.typography.labelMedium,
                                color = if (selected) {
                                    MaterialTheme.colorScheme.onPrimaryContainer
                                } else {
                                    MaterialTheme.colorScheme.onSurfaceVariant
                                },
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                            )
                        }
                    }
                }

                Text(
                    text = "选择项目",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.primary,
                )
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    selectedHost?.projects.orEmpty().forEach { project ->
                        Surface(
                            onClick = { selectedProjectId = project.id },
                            shape = RoundedCornerShape(10.dp),
                            color = if (project.id == selectedProjectId) {
                                MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.45f)
                            } else {
                                Color.Transparent
                            },
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 4.dp),
                            ) {
                                RadioButton(
                                    selected = project.id == selectedProjectId,
                                    onClick = { selectedProjectId = project.id },
                                )
                                Spacer(modifier = Modifier.width(4.dp))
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
            }
        },
        confirmButton = {
            Button(
                onClick = { selectedProjectId?.let(onConfirm) },
                enabled = selectedProjectId != null,
                shape = RoundedCornerShape(12.dp),
            ) {
                Text("打开")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("取消")
            }
        },
    )
}
