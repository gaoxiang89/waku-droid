package com.waku.mobile.ui.screens

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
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
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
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
import com.waku.mobile.ui.theme.WakuStatusColors
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobileHostKind
import uniffi.waku_mobile_core.MobileHostSummary
import kotlin.math.roundToInt

/**
 * Page 3 (Connections & Settings):
 * - Multi-PC gateway list & switcher + Scan QR / Manual Pair entry
 * - Connected & saved Local/WSL/SSH hosts with remote Reconnect button
 * - Font size slider, theme selector, keep-screen-on, biometric lock, background monitor service
 * - Custom quick-command macro editor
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
        topBar = {
            TopAppBar(
                title = { Text("Connections & Settings") },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                    }
                },
            )
        },
    ) { innerPadding ->
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            // 1. Paired Desktop Gateways (Multi-PC)
            item(key = "section-gateways") {
                SectionHeader(title = "Paired Desktop Gateways")
            }

            if (gateways.isEmpty()) {
                item(key = "no-gateways") {
                    Text(
                        text = "No paired desktop gateways yet.",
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
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Icon(
                        imageVector = Icons.Default.QrCodeScanner,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp),
                    )
                    Spacer(modifier = Modifier.width(8.dp))
                    Text("Scan QR / Manual Pair New Computer")
                }
            }

            // 2. Desktop-Managed Hosts (Local / WSL / SSH)
            item(key = "section-hosts") {
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                Spacer(modifier = Modifier.height(8.dp))
                SectionHeader(title = "Desktop Hosts (Local / WSL / SSH)")
            }

            if (hosts.isEmpty()) {
                item(key = "no-hosts") {
                    Text(
                        text = "Connect to an online desktop gateway to view hosts.",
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
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                Spacer(modifier = Modifier.height(8.dp))
                SectionHeader(title = "Terminal & App Preferences")
            }

            item(key = "pref-font-size") {
                Surface(
                    shape = RoundedCornerShape(12.dp),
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
                        ) {
                            Text("Terminal Font Size", style = MaterialTheme.typography.titleSmall)
                            Text(
                                text = "${preferences.fontSizeSp} sp",
                                style = MaterialTheme.typography.labelMedium,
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
                            shape = RoundedCornerShape(8.dp),
                            color = WakuStatusColors.TerminalBackground,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                text = "$ claude --resume  # 80x24 preview",
                                style = MaterialTheme.typography.bodyMedium.copy(
                                    fontFamily = FontFamily.Monospace,
                                    fontSize = preferences.fontSizeSp.sp,
                                ),
                                color = MaterialTheme.colorScheme.primary,
                                modifier = Modifier.padding(10.dp),
                            )
                        }
                    }
                }
            }

            item(key = "pref-theme") {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = MaterialTheme.colorScheme.surfaceContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("Theme", style = MaterialTheme.typography.titleSmall)
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            AppThemeMode.entries.forEach { mode ->
                                FilterChip(
                                    selected = preferences.themeMode == mode,
                                    onClick = { viewModel.setThemeMode(mode) },
                                    label = { Text(mode.displayLabel) },
                                )
                            }
                        }
                    }
                }
            }

            item(key = "pref-toggles") {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = MaterialTheme.colorScheme.surfaceContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp)) {
                        PreferenceToggleRow(
                            title = "Keep Screen On",
                            subtitle = "Prevent display sleep while watching live CLI output",
                            checked = preferences.keepScreenOn,
                            onCheckedChange = { viewModel.setKeepScreenOn(it) },
                        )
                        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                        PreferenceToggleRow(
                            title = "Biometric Unlock",
                            subtitle = if (biometricAvailable) {
                                "Require fingerprint / face / device PIN to open Narel Mobile"
                            } else {
                                "No biometric or screen lock enrolled on this device"
                            },
                            checked = preferences.biometricLockEnabled,
                            enabled = biometricAvailable,
                            onCheckedChange = { viewModel.setBiometricLock(it) },
                        )
                        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                        PreferenceToggleRow(
                            title = "Background Attention Monitor",
                            subtitle = "Notify when a CLI needs input. Android 15+ limits background sync to 6 hours per 24 hours.",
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
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                Spacer(modifier = Modifier.height(8.dp))
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    SectionHeader(title = "Custom Quick-Action Macros")
                    OutlinedButton(
                        onClick = { showAddMacroDialog = true },
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                    ) {
                        Icon(
                            Icons.Default.Add,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(modifier = Modifier.width(4.dp))
                        Text("Add", style = MaterialTheme.typography.labelMedium)
                    }
                }
            }

            if (preferences.customMacros.isEmpty()) {
                item(key = "no-macros") {
                    Text(
                        text = "No custom quick-action macros configured.",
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
            title = { Text("Forget ${gateway.displayHost}?") },
            text = { Text("This removes the local token. You will need to pair again to reconnect.") },
            confirmButton = {
                Button(onClick = {
                    pendingRemoval = null
                    viewModel.removeGateway(gateway.gatewayId)
                }) { Text("Forget") }
            },
            dismissButton = { TextButton(onClick = { pendingRemoval = null }) { Text("Cancel") } },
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
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
    )
}

@Composable
private fun GatewayRowCard(
    gateway: PairedGateway,
    onSelect: () -> Unit,
    onDelete: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        border = if (gateway.active) {
            BorderStroke(1.dp, MaterialTheme.colorScheme.primary)
        } else {
            BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)
        },
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onSelect),
    ) {
        Row(
            modifier = Modifier.padding(12.dp),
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
                    text = "${gateway.deviceName} · ${if (gateway.isReadOnly) "Read-only" else "Full access"} · v${gateway.protocolVersion}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            IconButton(onClick = onDelete) {
                Icon(
                    imageVector = Icons.Default.Delete,
                    contentDescription = "Remove gateway",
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
        MobileHostConnectionState.CONNECTED -> WakuStatusColors.Online to "Connected"
        MobileHostConnectionState.CONNECTING -> WakuStatusColors.Warning to "Connecting"
        MobileHostConnectionState.RECONNECTING -> WakuStatusColors.Warning to "Reconnecting"
        MobileHostConnectionState.DISCONNECTED -> WakuStatusColors.Exited to "Disconnected"
        MobileHostConnectionState.ERROR -> WakuStatusColors.Error to "Error"
        MobileHostConnectionState.UNKNOWN -> WakuStatusColors.Exited to "Unknown"
    }

    val canReconnect = host.allowed &&
        host.saved &&
        host.kind != MobileHostKind.LOCAL &&
        host.state != MobileHostConnectionState.CONNECTED

    Surface(
        shape = RoundedCornerShape(12.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier.padding(12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(10.dp)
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
                    text = "$kindLabel · $stateLabel · ${host.projects.size} projects" +
                        if (!host.allowed) " · Restricted" else "",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (canReconnect) {
                OutlinedButton(
                    onClick = onReconnect,
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                ) {
                    Icon(
                        imageVector = Icons.Default.Refresh,
                        contentDescription = null,
                        modifier = Modifier.size(15.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text("Reconnect", style = MaterialTheme.typography.labelMedium)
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
        shape = RoundedCornerShape(10.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(macro.label, style = MaterialTheme.typography.titleSmall)
                Text(
                    text = macro.payload + if (macro.submitWithEnter) " ↵" else "",
                    style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            IconButton(onClick = onDelete) {
                Icon(
                    imageVector = Icons.Default.Delete,
                    contentDescription = "Delete macro",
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
        title = { Text("Add Quick-Action Macro") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(
                    value = label,
                    onValueChange = { label = it },
                    label = { Text("Pill Label (e.g. Continue)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = payload,
                    onValueChange = { payload = it },
                    label = { Text("Command / Reply Text") },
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
                    Text("Submit with Enter (\\r)", style = MaterialTheme.typography.bodyMedium)
                }
            }
        },
        confirmButton = {
            Button(
                onClick = { onConfirm(label, payload, submitWithEnter) },
                enabled = label.isNotBlank(),
            ) {
                Text("Add")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        },
    )
}
