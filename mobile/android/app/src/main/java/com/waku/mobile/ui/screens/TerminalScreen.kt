package com.waku.mobile.ui.screens

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.PackageManager
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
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
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.ChatBubbleOutline
import androidx.compose.material.icons.filled.CameraAlt
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.SyncProblem
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.waku.mobile.data.TerminalDisplayMode
import com.waku.mobile.data.TerminalInputMode
import com.waku.mobile.data.sessionKey
import com.waku.mobile.terminal.ComposerQuickActionsBar
import com.waku.mobile.terminal.DirectPtyExtraKeysBar
import com.waku.mobile.terminal.TerminalCanvasView
import com.waku.mobile.ui.AppViewModel
import com.waku.mobile.ui.theme.WakuStatusColors
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobilePermissionTier
import uniffi.waku_mobile_core.MobileResizeController
import java.io.File
import java.nio.charset.StandardCharsets

/**
 * Page 2 (Core CLI Conversation View):
 * - Top bar: session title + host/project subtitle + Close Terminal confirmation menu
 * - Sibling-pane switcher pills (other sessions in same project)
 * - Display Mode selector: Follow Desktop / Mobile Fit (disabled when RemoteDesktop) / Text Reader
 * - Non-blocking "Reconnecting... (input paused)" banner preserving the last rendered frame
 * - Center: Termux renderer OR Text Reader SelectionContainer
 * - Bottom: Default Native Chat Composer (CJK IME + voice + image upload + quick-action pills)
 *   with 1-tap toggle to Direct PTY Keyboard Mode + Extra Keys bar
 * - Strictly enforces ReadOnly permission tier
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TerminalScreen(
    viewModel: AppViewModel,
    hostId: String,
    sessionId: String,
    runtimeId: String,
    onSwitchSession: (hostId: String, sessionId: String, runtimeId: String) -> Unit,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val connectionState by viewModel.connectionState.collectAsStateWithLifecycle()
    val helloInfo by viewModel.helloInfo.collectAsStateWithLifecycle()
    val activeGateway by viewModel.activeGateway.collectAsStateWithLifecycle()
    val hosts by viewModel.hosts.collectAsStateWithLifecycle()
    val sessions by viewModel.sessions.collectAsStateWithLifecycle()
    val attached by viewModel.activeTerminal.collectAsStateWithLifecycle()
    val activeTerminal = attached?.takeIf { it.matches(hostId, sessionId, runtimeId) }
    val composerDrafts by viewModel.composerDrafts.collectAsStateWithLifecycle()
    val preferences by viewModel.preferences.collectAsStateWithLifecycle()

    val bridge = viewModel.terminalBridge
    val terminalRevision by bridge.revision.collectAsStateWithLifecycle()
    val cursorAppMode by bridge.cursorKeysAppMode.collectAsStateWithLifecycle()

    var showMoreMenu by remember { mutableStateOf(false) }
    var showCloseConfirmDialog by remember { mutableStateOf(false) }
    var ctrlLatched by remember { mutableStateOf(false) }
    var altLatched by remember { mutableStateOf(false) }
    var lastRequestedFitGrid by remember { mutableStateOf<Pair<Int, Int>?>(null) }

    BackHandler(onBack = onBack)
    val isOnline = connectionState is ConnectionState.Online
    val isHostConnected = hosts.any { it.id == hostId && it.state == MobileHostConnectionState.CONNECTED }
    // A failed attach leaves no active terminal, so either link returning retries it.
    LaunchedEffect(hostId, sessionId, runtimeId, isOnline, isHostConnected) {
        if (!isOnline || activeTerminal != null) return@LaunchedEffect
        lastRequestedFitGrid = null
        viewModel.attachToSession(hostId, sessionId, runtimeId)
    }

    val currentSession = remember(sessions, hostId, sessionId) {
        sessions.firstOrNull { it.hostId == hostId && it.sessionId == sessionId }
    }
    val hostSummary = remember(hosts, hostId) {
        hosts.firstOrNull { it.id == hostId }
    }
    val siblingSessions = remember(sessions, currentSession, hostId) {
        val projId = currentSession?.projectId
        if (projId != null) {
            sessions.filter { it.hostId == hostId && it.projectId == projId }
        } else {
            emptyList()
        }
    }

    val isReadOnly = helloInfo?.permissionTier == MobilePermissionTier.READ_ONLY ||
        (helloInfo == null && activeGateway?.isReadOnly == true)
    val isExited = activeTerminal?.exited ?: currentSession?.exited ?: false
    val controlledBy = activeTerminal?.controlledBy ?: MobileResizeController.UNCONTROLLED
    val isRemoteDesktopLocked = controlledBy == MobileResizeController.REMOTE_DESKTOP
    val displayMode = activeTerminal?.displayMode ?: TerminalDisplayMode.FOLLOW_DESKTOP
    val inputMode = if (isReadOnly) {
        TerminalInputMode.COMPOSER
    } else {
        activeTerminal?.inputMode ?: TerminalInputMode.COMPOSER
    }
    val canWrite = !isReadOnly && isOnline && !isExited && activeTerminal?.attaching == false

    val hostName = hostSummary?.name ?: hostId
    val projectName = currentSession?.projectName ?: "General"
    val sessionTitle = currentSession?.title?.takeIf { it.isNotBlank() }
        ?: currentSession?.cwdDisplay
        ?: "CLI Session"

    val draftKey = sessionKey(hostId, sessionId)
    val draftText = composerDrafts[draftKey].orEmpty()
    val canSubmit = canWrite && draftText.isNotBlank() && activeTerminal?.uploadingAttachment != true
    var showAttachmentMenu by remember { mutableStateOf(false) }
    var pendingPhoto by rememberSaveable(hostId, sessionId) { mutableStateOf<String?>(null) }
    fun photoUri(file: File) = FileProvider.getUriForFile(context, "${context.packageName}.photos", file)
    val takePicture = rememberLauncherForActivityResult(ActivityResultContracts.TakePicture()) { success ->
        val file = pendingPhoto?.let { File(it) } ?: return@rememberLauncherForActivityResult
        pendingPhoto = null
        if (success) {
            viewModel.uploadImageAttachment(context.contentResolver, photoUri(file), hostId, sessionId, file)
        } else {
            file.delete()
        }
    }
    fun launchCamera() {
        try {
            val dir = File(context.cacheDir, "camera").apply { mkdirs() }
            val file = File.createTempFile("photo-", ".jpg", dir)
            pendingPhoto = file.path
            takePicture.launch(photoUri(file))
        } catch (_: Exception) {
            pendingPhoto?.let { File(it).delete() }
            pendingPhoto = null
            Toast.makeText(context, "Camera unavailable", Toast.LENGTH_SHORT).show()
        }
    }
    val cameraPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        if (it) launchCamera()
    }

    val imagePickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.PickVisualMedia(),
    ) { uri ->
        if (uri != null) {
            viewModel.uploadImageAttachment(
                contentResolver = context.contentResolver,
                uri = uri,
                hostId = hostId,
                sessionId = sessionId,
            )
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                    }
                },
                title = {
                    Column {
                        Text(
                            text = sessionTitle,
                            style = MaterialTheme.typography.titleMedium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        val dims = activeTerminal?.let { " · ${it.cols}×${it.rows}" }.orEmpty()
                        Text(
                            text = "$hostName · $projectName$dims",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                },
                actions = {
                    if (!isReadOnly) {
                        Box {
                            IconButton(onClick = { showMoreMenu = true }) {
                                Icon(Icons.Default.MoreVert, contentDescription = "More actions")
                            }
                            DropdownMenu(
                                expanded = showMoreMenu,
                                onDismissRequest = { showMoreMenu = false },
                            ) {
                                DropdownMenuItem(
                                    text = { Text("Close Terminal") },
                                    leadingIcon = {
                                        Icon(
                                            Icons.Default.Close,
                                            contentDescription = null,
                                            tint = MaterialTheme.colorScheme.error,
                                        )
                                    },
                                    onClick = {
                                        showMoreMenu = false
                                        showCloseConfirmDialog = true
                                    },
                                )
                            }
                        }
                    }
                },
            )
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .imePadding()
                .navigationBarsPadding(),
        ) {
            // 1. Sibling pane switcher pills (flattened desktop split panes in same project)
            if (siblingSessions.size > 1) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 10.dp, vertical = 4.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    siblingSessions.forEach { sibling ->
                        val isSelected = sibling.sessionId == sessionId
                        val label = sibling.groupLabel?.takeIf { it.isNotBlank() }
                            ?: sibling.title?.takeIf { it.isNotBlank() }
                            ?: sibling.cwdDisplay
                        FilterChip(
                            selected = isSelected,
                            onClick = {
                                if (!isSelected) {
                                    onSwitchSession(
                                        sibling.hostId,
                                        sibling.sessionId,
                                        sibling.runtimeId,
                                    )
                                }
                            },
                            label = {
                                Text(
                                    text = label,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            },
                        )
                    }
                }
            }

            // 2. Display mode selector: Follow Desktop / Mobile Fit / Text Reader
            DisplayModeStrip(
                selectedMode = displayMode,
                isReadOnly = isReadOnly,
                isRemoteDesktopLocked = isRemoteDesktopLocked,
                suggestMobileFit = currentSession?.desktopViewing == false &&
                    displayMode == TerminalDisplayMode.FOLLOW_DESKTOP &&
                    !isReadOnly &&
                    !isRemoteDesktopLocked,
                onSelectMode = { mode ->
                    lastRequestedFitGrid = null
                    viewModel.setDisplayMode(mode)
                },
            )

            // 3. Non-blocking Reconnecting banner (preserves last rendered frame!)
            if (!isOnline) {
                Surface(
                    color = MaterialTheme.colorScheme.tertiaryContainer,
                    contentColor = MaterialTheme.colorScheme.onTertiaryContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Default.SyncProblem,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                        )
                        val bannerText = when (connectionState) {
                            is ConnectionState.Reconnecting ->
                                "Reconnecting... (input paused)"
                            is ConnectionState.AuthFailed ->
                                "Authentication failed — input paused"
                            is ConnectionState.UpgradeRequired ->
                                "Client upgrade required — input paused"
                            else -> "Connection interrupted — reconnecting... (input paused)"
                        }
                        Text(
                            text = bannerText,
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }

            // 4. Read-Only badge
            if (isReadOnly) {
                Surface(
                    color = MaterialTheme.colorScheme.secondaryContainer,
                    contentColor = MaterialTheme.colorScheme.onSecondaryContainer,
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Default.Visibility,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                        )
                        Text(
                            text = "Read-only device · Viewing live CLI output only (input, uploads, resize & close disabled)",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
            }

            // 5. Center terminal viewport OR Text Reader selectable plain text
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .background(WakuStatusColors.TerminalBackground),
            ) {
                if (activeTerminal == null) {
                    if (isOnline) {
                        Button(
                            onClick = { viewModel.attachToSession(hostId, sessionId, runtimeId) },
                            modifier = Modifier.align(Alignment.Center),
                        ) { Text("Retry connection") }
                    }
                } else if (displayMode == TerminalDisplayMode.TEXT_READER) {
                    val transcriptText by bridge.transcriptText.collectAsStateWithLifecycle(initialValue = "")
                    TextReaderPane(
                        text = transcriptText,
                        fontSizeSp = preferences.fontSizeSp,
                        onCopyAll = {
                            copyToClipboard(context, transcriptText)
                        },
                        modifier = Modifier.fillMaxSize(),
                    )
                } else {
                    TerminalCanvasView(
                        bridge = bridge,
                        revision = terminalRevision,
                        baseFontSizeSp = preferences.fontSizeSp,
                        displayMode = displayMode,
                        inputMode = inputMode,
                        canWrite = canWrite,
                        ctrlLatched = ctrlLatched,
                        altLatched = altLatched,
                        onConsumeLatchedModifiers = {
                            ctrlLatched = false
                            altLatched = false
                        },
                        onSendRawBytes = { bytes ->
                            viewModel.sendRawBytes(hostId, sessionId, runtimeId, bytes)
                        },
                        onMobileFitGridChanged = { fitCols, fitRows ->
                            if (!isReadOnly &&
                                !isRemoteDesktopLocked &&
                                displayMode == TerminalDisplayMode.MOBILE_FIT &&
                                lastRequestedFitGrid != (fitCols to fitRows)
                            ) {
                                lastRequestedFitGrid = fitCols to fitRows
                                viewModel.requestMobileFitResize(fitCols, fitRows)
                            }
                        },
                        onFontSizeScaled = { nextSp ->
                            viewModel.setFontSizeSp(nextSp)
                        },
                        modifier = Modifier.fillMaxSize(),
                    )
                }

                if (activeTerminal?.attaching == true) {
                    Surface(
                        color = MaterialTheme.colorScheme.surface.copy(alpha = 0.85f),
                        shape = RoundedCornerShape(10.dp),
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(10.dp),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            CircularProgressIndicator(
                                strokeWidth = 2.dp,
                                modifier = Modifier.size(14.dp),
                            )
                            Text("Syncing...", style = MaterialTheme.typography.labelSmall)
                        }
                    }
                }
            }

            // 6. Bottom input controls (hidden for ReadOnly devices)
            if (!isReadOnly) {
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)

                if (inputMode == TerminalInputMode.COMPOSER) {
                    // Quick-action pills above the native chat composer
                    ComposerQuickActionsBar(
                        enabled = canWrite,
                        cursorAppMode = cursorAppMode,
                        customMacros = preferences.customMacros,
                        onSendRaw = { bytes ->
                            viewModel.sendRawBytes(hostId, sessionId, runtimeId, bytes)
                        },
                        onRunMacro = { macro ->
                            viewModel.runQuickMacro(hostId, sessionId, runtimeId, macro)
                        },
                    )

                    // Native multiline Chat Composer (CJK IME + voice + image upload + 1-tap Direct PTY toggle)
                    Surface(
                        color = MaterialTheme.colorScheme.surface,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 8.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.Bottom,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Box {
                                IconButton(
                                    onClick = { showAttachmentMenu = true },
                                    enabled = canWrite && activeTerminal?.uploadingAttachment != true,
                                    modifier = Modifier.size(40.dp),
                                ) {
                                    if (activeTerminal?.uploadingAttachment == true) {
                                        CircularProgressIndicator(strokeWidth = 2.dp, modifier = Modifier.size(20.dp))
                                    } else {
                                        Icon(Icons.Default.Image, contentDescription = "Attach image")
                                    }
                                }
                                DropdownMenu(
                                    expanded = showAttachmentMenu && canWrite,
                                    onDismissRequest = { showAttachmentMenu = false },
                                ) {
                                    DropdownMenuItem(
                                        text = { Text("Choose image") },
                                        leadingIcon = { Icon(Icons.Default.Image, null) },
                                        onClick = {
                                            showAttachmentMenu = false
                                            imagePickerLauncher.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                                        },
                                    )
                                    DropdownMenuItem(
                                        text = { Text("Take photo") },
                                        leadingIcon = { Icon(Icons.Default.CameraAlt, null) },
                                        onClick = {
                                            showAttachmentMenu = false
                                            if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                                                PackageManager.PERMISSION_GRANTED
                                            ) launchCamera() else cameraPermission.launch(Manifest.permission.CAMERA)
                                        },
                                    )
                                }
                            }

                            OutlinedTextField(
                                value = draftText,
                                onValueChange = { next ->
                                    viewModel.updateComposerDraft(hostId, sessionId, next)
                                },
                                placeholder = {
                                    Text(
                                        text = if (isExited) {
                                            "Session exited"
                                        } else {
                                            "Message CLI (IME / voice)..."
                                        },
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                },
                                maxLines = 4,
                                enabled = !isExited,
                                shape = RoundedCornerShape(14.dp),
                                modifier = Modifier.weight(1f),
                            )

                            // 1-tap toggle to Direct PTY Keyboard Mode
                            IconButton(
                                onClick = { viewModel.setInputMode(TerminalInputMode.DIRECT_PTY) },
                                enabled = canWrite,
                                modifier = Modifier.size(40.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Default.Keyboard,
                                    contentDescription = "Switch to Direct PTY keyboard",
                                )
                            }

                            // Send message via bracketed paste + \r (draft preserved on error)
                            IconButton(
                                onClick = {
                                    viewModel.sendComposerMessage(
                                        hostId = hostId,
                                        sessionId = sessionId,
                                        runtimeId = runtimeId,
                                        text = draftText,
                                        bracketedPaste = true,
                                    )
                                },
                                enabled = canSubmit,
                                modifier = Modifier.size(40.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.AutoMirrored.Filled.Send,
                                    contentDescription = "Send to CLI",
                                    tint = if (canSubmit) {
                                        MaterialTheme.colorScheme.primary
                                    } else {
                                        MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.4f)
                                    },
                                )
                            }
                        }
                    }
                } else {
                    // Direct PTY Keyboard Mode with fixed Extra Keys Bar
                    Surface(
                        color = MaterialTheme.colorScheme.surfaceContainerLow,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Column(modifier = Modifier.fillMaxWidth()) {
                            DirectPtyExtraKeysBar(
                                enabled = canWrite,
                                ctrlLatched = ctrlLatched,
                                altLatched = altLatched,
                                cursorAppMode = cursorAppMode,
                                onToggleCtrl = { ctrlLatched = !ctrlLatched },
                                onToggleAlt = { altLatched = !altLatched },
                                onSendRaw = { bytes ->
                                    ctrlLatched = false
                                    altLatched = false
                                    viewModel.sendRawBytes(
                                        hostId,
                                        sessionId,
                                        runtimeId,
                                        bytes,
                                    )
                                },
                                onPasteClipboard = {
                                    val pasted = readFromClipboard(context)
                                    if (!pasted.isNullOrEmpty()) {
                                        // Wrap pasted text in bracketed paste without trailing \r
                                        val sanitized = pasted.replace("\u001B[201~", "")
                                        val wrapped = "\u001B[200~$sanitized\u001B[201~"
                                        viewModel.sendRawBytes(
                                            hostId,
                                            sessionId,
                                            runtimeId,
                                            wrapped.toByteArray(StandardCharsets.UTF_8),
                                        )
                                    }
                                },
                            )

                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 12.dp, vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text(
                                    text = buildString {
                                        append("Direct PTY mode · tap terminal to type")
                                        if (ctrlLatched) append(" · CTRL")
                                        if (altLatched) append(" · ALT")
                                    },
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                OutlinedButton(
                                    onClick = {
                                        ctrlLatched = false
                                        altLatched = false
                                        viewModel.setInputMode(TerminalInputMode.COMPOSER)
                                    },
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 2.dp),
                                    modifier = Modifier.height(30.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Default.ChatBubbleOutline,
                                        contentDescription = null,
                                        modifier = Modifier.size(14.dp),
                                    )
                                    Spacer(modifier = Modifier.width(6.dp))
                                    Text("Composer", style = MaterialTheme.typography.labelMedium)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showCloseConfirmDialog) {
        AlertDialog(
            onDismissRequest = { showCloseConfirmDialog = false },
            title = { Text("Close CLI Terminal?") },
            text = {
                Text(
                    "This will terminate \"$sessionTitle\" running on host \"$hostName\" (project \"$projectName\"). Any running CLI process inside this terminal will be closed.",
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        showCloseConfirmDialog = false
                        viewModel.closeTerminal(hostId, sessionId, runtimeId) {
                            onBack()
                        }
                    },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = MaterialTheme.colorScheme.error,
                        contentColor = MaterialTheme.colorScheme.onError,
                    ),
                ) {
                    Text("Close Terminal")
                }
            },
            dismissButton = {
                TextButton(onClick = { showCloseConfirmDialog = false }) {
                    Text("Cancel")
                }
            },
        )
    }
}

@Composable
private fun DisplayModeStrip(
    selectedMode: TerminalDisplayMode,
    isReadOnly: Boolean,
    isRemoteDesktopLocked: Boolean,
    suggestMobileFit: Boolean,
    onSelectMode: (TerminalDisplayMode) -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surfaceContainerLow)
            .padding(horizontal = 10.dp, vertical = 4.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            TerminalDisplayMode.entries.forEach { mode ->
                val isMobileFit = mode == TerminalDisplayMode.MOBILE_FIT
                val enabled = !isMobileFit || (!isRemoteDesktopLocked && !isReadOnly)
                FilterChip(
                    selected = selectedMode == mode,
                    enabled = enabled,
                    onClick = { onSelectMode(mode) },
                    label = {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            if (isMobileFit && isRemoteDesktopLocked) {
                                Icon(
                                    imageVector = Icons.Default.Lock,
                                    contentDescription = null,
                                    modifier = Modifier.size(13.dp),
                                )
                            }
                            Text(mode.label, style = MaterialTheme.typography.labelMedium)
                        }
                    },
                )
            }
        }
        if (isRemoteDesktopLocked) {
            Text(
                text = "Mobile Fit unavailable: dimensions are locked by the remote desktop.",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(start = 2.dp, bottom = 2.dp),
            )
        } else if (suggestMobileFit) {
            Text(
                text = "Tip: desktop is not viewing this pane — tap Mobile Fit to reflow to phone width.",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.primary,
                modifier = Modifier.padding(start = 2.dp, bottom = 2.dp),
            )
        }
    }
}

@Composable
private fun TextReaderPane(
    text: String,
    fontSizeSp: Int,
    onCopyAll: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scrollState = rememberScrollState()

    Column(
        modifier = modifier
            .background(MaterialTheme.colorScheme.background),
    ) {
        Surface(
            color = MaterialTheme.colorScheme.surfaceContainer,
            border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "Text Reader · long-press to select & copy",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                TextButton(
                    onClick = onCopyAll,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                ) {
                    Icon(
                        imageVector = Icons.Default.ContentCopy,
                        contentDescription = null,
                        modifier = Modifier.size(15.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text("Copy All", style = MaterialTheme.typography.labelMedium)
                }
            }
        }

        SelectionContainer(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
                .verticalScroll(scrollState)
                .padding(14.dp),
        ) {
            Text(
                text = text.ifEmpty { "(No terminal output yet)" },
                style = MaterialTheme.typography.bodyMedium.copy(
                    fontFamily = FontFamily.Monospace,
                    fontSize = fontSizeSp.sp,
                    lineHeight = (fontSizeSp + 6).sp,
                ),
                color = MaterialTheme.colorScheme.onBackground,
            )
        }
    }
}

private fun copyToClipboard(context: Context, text: String) {
    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        ?: return
    clipboard.setPrimaryClip(ClipData.newPlainText("Narel CLI Transcript", text))
}

private fun readFromClipboard(context: Context): String? {
    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        ?: return null
    val clip = clipboard.primaryClip ?: return null
    if (clip.itemCount <= 0) return null
    return clip.getItemAt(0).coerceToText(context)?.toString()
}
