package com.waku.mobile.ui.screens

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.waku.mobile.data.AppPreferences
import com.waku.mobile.data.AppThemeMode
import com.waku.mobile.data.PairedGateway
import com.waku.mobile.data.QuickActionMacro
import com.waku.mobile.platform.BiometricGate
import com.waku.mobile.ui.AppViewModel
import com.waku.mobile.ui.theme.WakuMonoFontFamily
import com.waku.mobile.ui.theme.WakuStatusColors
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobileHostKind
import uniffi.waku_mobile_core.MobileHostSummary
import kotlin.math.roundToInt

/**
 * Page 3 (Connections & Settings) — borderless grouped Obsidian layout.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    viewModel: AppViewModel,
    onOpenPairing: () -> Unit,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val gateways by viewModel.gateways.collectAsStateWithLifecycle()
    val hosts by viewModel.hosts.collectAsStateWithLifecycle()
    val preferences by viewModel.preferences.collectAsStateWithLifecycle()

    val biometricAvailable = remember { BiometricGate.isAvailable(context) }
    var showAddMacroDialog by remember { mutableStateOf(false) }
    var pendingRemoval by remember { mutableStateOf<PairedGateway?>(null) }

    val notificationPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission(),
    ) { granted ->
        if (granted) {
            viewModel.setMonitorServiceEnabled(true)
        }
    }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = MaterialTheme.colorScheme.background,
                ),
                title = { Text("连接与设置") },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
            )
        },
    ) { innerPadding ->
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
            contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            // 1. Paired Desktop Gateways (Multi-PC)
            item(key = "section-gateways") {
                SectionHeader(title = "已配对的桌面网关")
            }

            if (gateways.isEmpty()) {
                item(key = "no-gateways") {
                    Text(
                        text = "尚未配对任何桌面设备。",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            } else {
                items(items = gateways, key = { "gw-${it.gatewayId}" }) { gateway ->
                    GatewayRowCard(
                        gateway = gateway,
                        onSelect = { viewModel.switchGateway(gateway.gatewayId) },
                        onDelete = { pendingRemoval = gateway },
                    )
                }
            }

            item(key = "pair-btn") {
                Button(
                    onClick = onOpenPairing,
                    shape = RoundedCornerShape(14.dp),
                    contentPadding = PaddingValues(vertical = 12.dp),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.QrCodeScanner,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp),
                    )
                    Spacer(modifier = Modifier.width(8.dp))
                    Text("扫码 / 手动配对新电脑")
                }
            }

            // 2. Desktop-Managed Hosts
            item(key = "section-hosts") {
                Spacer(modifier = Modifier.height(6.dp))
                SectionHeader(title = "桌面主机（Local / WSL / SSH）")
            }

            if (hosts.isEmpty()) {
                item(key = "no-hosts") {
                    Text(
                        text = "连接在线桌面网关后可查看主机列表。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            } else {
                items(items = hosts, key = { "host-${it.id}" }) { host ->
                    HostStatusCard(
                        host = host,
                        onReconnect = { viewModel.reconnectHost(host.id) },
                    )
                }
            }

            // 3. Display & Behavior Preferences
            item(key = "section-prefs") {
                Spacer(modifier = Modifier.height(6.dp))
                SectionHeader(title = "终端与外观")
            }

            item(key = "pref-font-size") {
                Surface(
                    shape = RoundedCornerShape(14.dp),
                    color = MaterialTheme.colorScheme.surfaceContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("终端字号", style = MaterialTheme.typography.titleSmall)
                            Text(
                                text = "${preferences.fontSizeSp} sp",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.primary,
                            )
                        }
                        Slider(
                            value = preferences.fontSizeSp.toFloat(),
                            onValueChange = { viewModel.setFontSizeSp(it.roundToInt()) },
                            valueRange = AppPreferences.MIN_FONT_SIZE_SP.toFloat()..
                                AppPreferences.MAX_FONT_SIZE_SP.toFloat(),
                            steps = AppPreferences.MAX_FONT_SIZE_SP - AppPreferences.MIN_FONT_SIZE_SP - 1,
                        )
                        Surface(
                            shape = RoundedCornerShape(10.dp),
                            color = WakuStatusColors.TerminalBackground,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                text = buildAnnotatedString {
                                    withStyle(SpanStyle(color = Color(0xFF7AA2F7))) { append("❯ ") }
                                    withStyle(SpanStyle(color = WakuStatusColors.TerminalForeground)) {
                                        append("antigravity ")
                                    }
                                    withStyle(SpanStyle(color = WakuStatusColors.Online)) { append("ctx 12%") }
                                },
                                fontFamily = WakuMonoFontFamily,
                                fontSize = preferences.fontSizeSp.sp,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                            )
                        }
                    }
                }
            }

            item(key = "pref-theme") {
                Surface(
                    shape = RoundedCornerShape(14.dp),
                    color = MaterialTheme.colorScheme.surfaceContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text("主题", style = MaterialTheme.typography.titleSmall)
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            AppThemeMode.entries.forEach { mode ->
                                val selected = preferences.themeMode == mode
                                val label = when (mode) {
                                    AppThemeMode.SYSTEM -> "跟随系统"
                                    AppThemeMode.DARK -> "深色"
                                    AppThemeMode.LIGHT -> "浅色"
                                }
                                Surface(
                                    onClick = { viewModel.setThemeMode(mode) },
                                    shape = RoundedCornerShape(10.dp),
                                    color = if (selected) {
                                        MaterialTheme.colorScheme.primaryContainer
                                    } else {
                                        MaterialTheme.colorScheme.surfaceContainerHigh
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Box(
                                        contentAlignment = Alignment.Center,
                                        modifier = Modifier.padding(vertical = 9.dp),
                                    ) {
                                        Text(
                                            text = label,
                                            style = MaterialTheme.typography.labelMedium,
                                            color = if (selected) {
                                                MaterialTheme.colorScheme.onPrimaryContainer
                                            } else {
                                                MaterialTheme.colorScheme.onSurfaceVariant
                                            },
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }

            item(key = "pref-toggles") {
                Surface(
                    shape = RoundedCornerShape(14.dp),
                    color = MaterialTheme.colorScheme.surfaceContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(modifier = Modifier.padding(horizontal = 14.dp, vertical = 4.dp)) {
                        PreferenceToggleRow(
                            title = "屏幕常亮",
                            subtitle = "查看实时 CLI 输出时保持屏幕不休眠",
                            checked = preferences.keepScreenOn,
                            onCheckedChange = { viewModel.setKeepScreenOn(it) },
                        )
                        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
                        PreferenceToggleRow(
                            title = "生物识别锁",
                            subtitle = if (biometricAvailable) {
                                "打开 Narel 时验证指纹、面容或设备密码"
                            } else {
                                "此设备未设置锁屏或生物识别"
                            },
                            checked = preferences.biometricLockEnabled,
                            enabled = biometricAvailable,
                            onCheckedChange = { viewModel.setBiometricLock(it) },
                        )
                        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
                        PreferenceToggleRow(
                            title = "后台提醒监听",
                            subtitle = "CLI 等待审批或执行出错时推送通知（Android 15+ 每日后台同步上限 6 小时）",
                            checked = preferences.monitorServiceEnabled,
                            onCheckedChange = { enabled ->
                                if (enabled && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                                    val granted = ContextCompat.checkSelfPermission(
                                        context,
                                        Manifest.permission.POST_NOTIFICATIONS,
                                    ) == PackageManager.PERMISSION_GRANTED
                                    if (!granted) {
                                        notificationPermissionLauncher.launch(
                                            Manifest.permission.POST_NOTIFICATIONS,
                                        )
                                        return@PreferenceToggleRow
                                    }
                                }
                                viewModel.setMonitorServiceEnabled(enabled)
                            },
                        )
                    }
                }
            }

            // 4. Custom Quick-Action Macros
            item(key = "section-macros") {
                Spacer(modifier = Modifier.height(6.dp))
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    SectionHeader(title = "自定义快捷指令")
                    Surface(
                        onClick = { showAddMacroDialog = true },
                        shape = RoundedCornerShape(10.dp),
                        color = MaterialTheme.colorScheme.primaryContainer,
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Icon(
                                Icons.Rounded.Add,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.onPrimaryContainer,
                                modifier = Modifier.size(15.dp),
                            )
                            Text(
                                "新增",
                                style = MaterialTheme.typography.labelMedium,
                                color = MaterialTheme.colorScheme.onPrimaryContainer,
                            )
                        }
                    }
                }
            }

            if (preferences.customMacros.isEmpty()) {
                item(key = "no-macros") {
                    Text(
                        text = "暂无自定义快捷指令。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            } else {
                items(items = preferences.customMacros, key = { "macro-${it.id}" }) { macro ->
                    MacroRowCard(
                        macro = macro,
                        onDelete = { viewModel.deleteCustomMacro(macro.id) },
                    )
                }
            }
        }
    }

    pendingRemoval?.let { gateway ->
        AlertDialog(
            onDismissRequest = { pendingRemoval = null },
            title = { Text("移除 ${gateway.displayHost}？") },
            text = { Text("将删除本地配对凭证，后续需要重新扫码配对。") },
            confirmButton = {
                Button(onClick = {
                    pendingRemoval = null
                    viewModel.removeGateway(gateway.gatewayId)
                }) { Text("移除") }
            },
            dismissButton = { TextButton(onClick = { pendingRemoval = null }) { Text("取消") } },
        )
    }

    if (showAddMacroDialog) {
        AddMacroDialog(
            onDismiss = { showAddMacroDialog = false },
            onConfirm = { label, payload, submitWithEnter ->
                viewModel.addCustomMacro(label, payload, submitWithEnter)
                showAddMacroDialog = false
            },
        )
    }
}

@Composable
private fun SectionHeader(title: String) {
    Text(
        text = title,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.primary,
        fontWeight = FontWeight.SemiBold,
    )
}

@Composable
private fun GatewayRowCard(
    gateway: PairedGateway,
    onSelect: () -> Unit,
    onDelete: () -> Unit,
) {
    Surface(
        onClick = onSelect,
        shape = RoundedCornerShape(14.dp),
        color = if (gateway.active) {
            MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.45f)
        } else {
            MaterialTheme.colorScheme.surfaceContainer
        },
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            RadioButton(
                selected = gateway.active,
                onClick = onSelect,
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = gateway.displayHost,
                    style = MaterialTheme.typography.titleSmall,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "${gateway.deviceName} · ${if (gateway.isReadOnly) "只读" else "完全控制"} · v${gateway.protocolVersion}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            IconButton(onClick = onDelete) {
                Icon(
                    imageVector = Icons.Rounded.DeleteOutline,
                    contentDescription = "删除网关",
                    tint = MaterialTheme.colorScheme.error,
                )
            }
        }
    }
}

@Composable
private fun HostStatusCard(
    host: MobileHostSummary,
    onReconnect: () -> Unit,
) {
    val kindLabel = when (host.kind) {
        MobileHostKind.LOCAL -> "Local"
        MobileHostKind.WSL -> "WSL"
        MobileHostKind.SSH -> "SSH"
        MobileHostKind.UNKNOWN -> "Host"
    }
    val (dotColor, stateLabel) = when (host.state) {
        MobileHostConnectionState.CONNECTED -> WakuStatusColors.Online to "已连接"
        MobileHostConnectionState.CONNECTING -> WakuStatusColors.Warning to "连接中"
        MobileHostConnectionState.RECONNECTING -> WakuStatusColors.Warning to "重连中"
        MobileHostConnectionState.DISCONNECTED -> WakuStatusColors.Exited to "已断开"
        MobileHostConnectionState.ERROR -> WakuStatusColors.Error to "异常"
        MobileHostConnectionState.UNKNOWN -> WakuStatusColors.Exited to "未知"
    }

    val canReconnect = host.allowed &&
        host.saved &&
        host.kind != MobileHostKind.LOCAL &&
        host.state != MobileHostConnectionState.CONNECTED

    Surface(
        shape = RoundedCornerShape(14.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(9.dp)
                    .clip(CircleShape)
                    .background(dotColor),
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = host.name,
                    style = MaterialTheme.typography.titleSmall,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "$kindLabel · $stateLabel · ${host.projects.size} 个项目" +
                        if (!host.allowed) " · 受限" else "",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (canReconnect) {
                Surface(
                    onClick = onReconnect,
                    shape = RoundedCornerShape(10.dp),
                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Refresh,
                            contentDescription = null,
                            modifier = Modifier.size(14.dp),
                        )
                        Text("重连", style = MaterialTheme.typography.labelMedium)
                    }
                }
            }
        }
    }
}

@Composable
private fun PreferenceToggleRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    enabled: Boolean = true,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.titleSmall)
            Text(
                text = subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Switch(
            checked = checked,
            enabled = enabled,
            onCheckedChange = onCheckedChange,
        )
    }
}

@Composable
private fun MacroRowCard(
    macro: QuickActionMacro,
    onDelete: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(macro.label, style = MaterialTheme.typography.titleSmall)
                Text(
                    text = macro.payload + if (macro.submitWithEnter) " ↵" else "",
                    style = MaterialTheme.typography.bodySmall.copy(fontFamily = WakuMonoFontFamily),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            IconButton(onClick = onDelete) {
                Icon(
                    imageVector = Icons.Rounded.DeleteOutline,
                    contentDescription = "删除指令",
                    tint = MaterialTheme.colorScheme.error,
                )
            }
        }
    }
}

@Composable
private fun AddMacroDialog(
    onDismiss: () -> Unit,
    onConfirm: (label: String, payload: String, submitWithEnter: Boolean) -> Unit,
) {
    var label by remember { mutableStateOf("") }
    var payload by remember { mutableStateOf("") }
    var submitWithEnter by remember { mutableStateOf(true) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("新增快捷指令") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(
                    value = label,
                    onValueChange = { label = it },
                    label = { Text("按钮名称（如 Continue / 压缩）") },
                    singleLine = true,
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = payload,
                    onValueChange = { payload = it },
                    label = { Text("发送内容（支持 / 命令）") },
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { submitWithEnter = !submitWithEnter },
                ) {
                    Checkbox(
                        checked = submitWithEnter,
                        onCheckedChange = { submitWithEnter = it },
                    )
                    Text("自动附加回车提交 (\\r)", style = MaterialTheme.typography.bodyMedium)
                }
            }
        },
        confirmButton = {
            Button(
                onClick = { onConfirm(label, payload, submitWithEnter) },
                enabled = label.isNotBlank(),
                shape = RoundedCornerShape(12.dp),
            ) {
                Text("添加")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("取消")
            }
        },
    )
}
