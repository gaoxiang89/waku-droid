package com.waku.mobile.ui.screens

import android.content.Context
import android.content.Intent
import android.speech.RecognizerIntent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.BorderStroke
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.waku.mobile.data.GatewayRepository
import com.waku.mobile.ui.AppViewModel
import java.util.UUID
import kotlinx.coroutines.*
import org.json.JSONArray
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.MobileHostConnectionState

internal data class SlashCommandOption(
    val name: String,
    val description: String = "",
    val hint: String = "",
    val scope: String = "builtin",
)

internal fun parseSlashCommands(array: JSONArray?): List<SlashCommandOption> {
    if (array == null) return emptyList()
    val seen = LinkedHashSet<String>()
    return buildList {
        for (obj in array.objects()) {
            val name = obj.string("name").trim().trimStart('/')
            if (name.isEmpty() || name.any { it.isWhitespace() }) continue
            if (!seen.add(name.lowercase())) continue
            add(
                SlashCommandOption(
                    name = name,
                    description = obj.string("description").trim(),
                    hint = obj.string("hint").trim(),
                    scope = obj.string("scope").ifBlank { "builtin" },
                ),
            )
        }
    }
}

internal fun defaultSlashCommands(provider: String): List<SlashCommandOption> = buildList {
    if (provider == "codex") {
        add(SlashCommandOption("compact", "压缩当前对话上下文", "", "builtin"))
        add(SlashCommandOption("review", "审查代码改动（留空则审查未提交变更）", "[审查重点或要求]", "builtin"))
    }
    add(SlashCommandOption("model", "切换当前模型", "[模型名称或 ID]", "local"))
}

internal fun mergeSlashCommands(provider: String, remote: List<SlashCommandOption>): List<SlashCommandOption> {
    val seen = LinkedHashSet<String>()
    return buildList {
        for (item in remote + defaultSlashCommands(provider)) {
            if (seen.add(item.name.lowercase())) add(item)
        }
    }
}

internal fun slashCommandQuery(draft: String): String? {
    if (!draft.startsWith("/")) return null
    val rest = draft.drop(1)
    if (rest.any { it.isWhitespace() }) return null
    return rest
}

internal fun filterSlashCommands(commands: List<SlashCommandOption>, query: String): List<SlashCommandOption> {
    val q = query.trim()
    if (q.isEmpty()) return commands
    val prefix = commands.filter { it.name.startsWith(q, ignoreCase = true) }
    val contains = commands.filter {
        !it.name.startsWith(q, ignoreCase = true) &&
            (it.name.contains(q, ignoreCase = true) || it.description.contains(q, ignoreCase = true))
    }
    return prefix + contains
}

internal fun applySlashCommandSelection(cmd: SlashCommandOption): String =
    if (cmd.name.equals("compact", ignoreCase = true) && cmd.hint.isEmpty()) "/${cmd.name}" else "/${cmd.name} "

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ChatScreen(viewModel: AppViewModel, initialHost: String, initialId: String, back: () -> Unit) {
    val base = MaterialTheme.colorScheme
    val palette = if (base.background.luminance() < 0.5f) base.copy(
        background = Color(0xFF09090A), onBackground = Color(0xFFF4F4F5),
        surface = Color(0xFF121216), onSurface = Color(0xFFF4F4F5),
        onSurfaceVariant = Color(0xFFA6A6B0), surfaceContainer = Color(0xFF1D1D22),
        surfaceContainerLow = Color(0xFF131318), surfaceContainerHigh = Color(0xFF242429),
        outlineVariant = Color(0xFF34343B), primary = Color(0xFF95B7F6),
    ) else base
    MaterialTheme(colorScheme = palette) { ChatContent(viewModel, initialHost, initialId, back) }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ChatContent(viewModel: AppViewModel, initialHost: String, initialId: String, back: () -> Unit) {
    val gateway by viewModel.activeGateway.collectAsStateWithLifecycle()
    val hosts by viewModel.hosts.collectAsStateWithLifecycle()
    val connection by viewModel.connectionState.collectAsStateWithLifecycle()
    val filter by viewModel.hostFilter.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val scope = rememberCoroutineScope()
    val repository = viewModel.repository
    val device = rememberSaveable { gateway?.deviceId.orEmpty() }
    val targetHosts = remember(hosts) { hosts.filter { it.allowed && it.projects.isNotEmpty() } }
    val online = connection is ConnectionState.Online && gateway?.deviceId == device && !repository.isReadOnlyDevice()
    var hostId by rememberSaveable { mutableStateOf(initialHost) }
    var projectId by rememberSaveable { mutableStateOf("") }
    var provider by rememberSaveable { mutableStateOf("agy") }
    var id by rememberSaveable { mutableStateOf(initialId) }
    var plan by rememberSaveable { mutableStateOf(false) }
    var model by rememberSaveable { mutableStateOf("") }
    var models by remember { mutableStateOf(emptyList<Pair<String, String>>()) }
    var commands by remember(provider) { mutableStateOf(mergeSlashCommands(provider, emptyList())) }
    var showCommands by remember { mutableStateOf(false) }
    var title by rememberSaveable { mutableStateOf("") }
    var branch by remember { mutableStateOf("") }
    var available by remember { mutableStateOf<Set<String>?>(null) }
    var draft by rememberSaveable { mutableStateOf("") }
    var files by rememberSaveable { mutableStateOf(emptyList<String>()) }
    var sheet by remember { mutableStateOf("") }
    var error by remember { mutableStateOf("") }
    var syncError by remember { mutableStateOf("") }
    var sending by remember { mutableStateOf(false) }
    var retry by remember { mutableIntStateOf(0) }
    var loaded by remember { mutableStateOf(id.isEmpty()) }
    var transcript by remember { mutableStateOf(Transcript()) }
    val host = targetHosts.find { it.id == hostId }
    val project = host?.projects?.find { it.id == projectId }
    val connected = online && host?.state == MobileHostConnectionState.CONNECTED
    val fresh = id.isEmpty()
    val busy = transcript.busy
    val list = rememberLazyListState()
    var blocks by remember { mutableStateOf(emptyList<ChatBlock>()) }
    var menu by remember { mutableStateOf(false) }
    var confirmDelete by remember { mutableStateOf(false) }
    val preferences = remember(device) { "agent-selection-$device" }

    LaunchedEffect(gateway?.deviceId) {
        if (gateway != null && gateway?.deviceId != device) back()
    }
    LaunchedEffect(targetHosts, filter) {
        if (fresh && hostId.isEmpty() && targetHosts.isNotEmpty()) {
            val prefs = withContext(Dispatchers.IO) { context.getSharedPreferences(preferences, Context.MODE_PRIVATE).all }
            val matching = targetHosts.filter { it.matches(filter) }.ifEmpty { targetHosts }
            val first = matching.find { it.id == prefs["host"] }
                ?: matching.firstOrNull { it.state == MobileHostConnectionState.CONNECTED } ?: matching.first()
            hostId = first.id
            projectId = (first.projects.find { it.id == prefs["project"] } ?: first.projects.first()).id
            provider = prefs["provider"] as? String ?: "agy"
        }
    }
    // A new chat has no CLI process. Reuse the last advertised model list
    // for this device, host and provider until the first turn refreshes it.
    val modelKey = "models/$hostId/$provider"
    val commandKey = "commands/$hostId/$provider"
    LaunchedEffect(modelKey, fresh) {
        if (!fresh || hostId.isEmpty()) return@LaunchedEffect
        models = emptyList()
        models = withContext(Dispatchers.IO) {
            val data = context.getSharedPreferences(preferences, Context.MODE_PRIVATE).getString(modelKey, null)
            if (data == null) emptyList() else runCatching {
                JSONArray(data).objects().map { it.getString("id") to it.getString("name") }
            }.getOrDefault(emptyList())
        }
    }
    LaunchedEffect(commandKey) {
        if (hostId.isEmpty()) {
            commands = mergeSlashCommands(provider, emptyList())
            return@LaunchedEffect
        }
        val cached = withContext(Dispatchers.IO) {
            val data = context.getSharedPreferences(preferences, Context.MODE_PRIVATE).getString(commandKey, null)
            if (data == null) emptyList() else runCatching {
                parseSlashCommands(JSONArray(data))
            }.getOrDefault(emptyList())
        }
        commands = mergeSlashCommands(provider, cached)
    }
    LaunchedEffect(hostId, projectId, connected) {
        branch = ""
        available = null
        if (connected && projectId.isNotEmpty()) {
            try {
                val data = repository.agent(hostId, request("project").put("projectId", projectId))
                ensureActive()
                branch = data.string("branch")
                val installed = setOf("agy", "codex").filter { data.optBoolean(it) }.toSet()
                available = installed
                data.optJSONObject("commands")?.let { byProvider ->
                    val prefs = withContext(Dispatchers.IO) {
                        context.getSharedPreferences(preferences, Context.MODE_PRIVATE)
                    }
                    val editor = prefs.edit()
                    for (name in listOf("agy", "codex")) {
                        val arr = byProvider.optJSONArray(name)
                        val parsed = parseSlashCommands(arr)
                        if (parsed.isNotEmpty()) {
                            editor.putString("commands/$hostId/$name", arr.toString())
                            if (name == provider) {
                                commands = mergeSlashCommands(provider, parsed)
                            }
                        }
                    }
                    withContext(Dispatchers.IO) { editor.apply() }
                }
                if (fresh && installed.size == 1 && provider !in installed) {
                    provider = installed.first()
                    model = ""
                }
            } catch (e: Exception) {
                ensureActive()
                error = GatewayRepository.formatException(e)
            }
        }
    }

    // Poll only the visible live turn. Backgrounding, gateway switches and
    // transport loss cancel the reader, never the daemon job or user prompt.
    LaunchedEffect(lifecycle, connected, online, hostId, id, retry) {
        if (fresh || !online) return@LaunchedEffect
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (isActive) {
                try {
                    val before = transcript
                    val data = repository.agent(hostId, request("read", id).put("after", before.revision))
                    val (next, grouped) = withContext(Dispatchers.Default) {
                        val next = before.merge(data)
                        next to if (next.items !== before.items) groupItems(next.items) else null
                    }
                    if (grouped != null) blocks = grouped
                    ensureActive()
                    val chat = data.getJSONObject("chat")
                    val follow = !list.canScrollForward || before.items.isEmpty()
                    if (!loaded || projectId.isEmpty()) {
                        provider = chat.getString("provider")
                        projectId = chat.getString("projectId")
                        model = chat.string("model")
                        plan = chat.getBoolean("plan")
                    }
                    title = chat.getString("title")
                    val advertised = data.getJSONArray("models")
                    val choices = advertised.objects().map { it.getString("id") to it.getString("name") }
                    if (choices.isNotEmpty() && choices != models) {
                        models = choices
                        val key = "models/$hostId/$provider"
                        withContext(Dispatchers.IO) {
                            context.getSharedPreferences(preferences, Context.MODE_PRIVATE)
                                .edit().putString(key, advertised.toString()).apply()
                        }
                    }
                    val advertisedCommands = data.optJSONArray("commands")
                    val parsedCommands = parseSlashCommands(advertisedCommands)
                    if (parsedCommands.isNotEmpty()) {
                        val mergedCommands = mergeSlashCommands(provider, parsedCommands)
                        if (mergedCommands != commands) {
                            commands = mergedCommands
                            val key = "commands/$hostId/$provider"
                            withContext(Dispatchers.IO) {
                                context.getSharedPreferences(preferences, Context.MODE_PRIVATE)
                                    .edit().putString(key, advertisedCommands.toString()).apply()
                            }
                        }
                    }
                    transcript = next
                    loaded = true
                    syncError = ""
                    if (follow && next.items.isNotEmpty() && next.revision != before.revision) {
                        list.requestScrollToItem(blocks.lastIndex, 1000000)
                    }
                    if (!next.busy) break
                    delay(if (next.permission != null) 1500 else 350)
                } catch (e: Exception) {
                    ensureActive()
                    syncError = GatewayRepository.formatException(e)
                    delay(3000)
                }
            }
        }
    }

    fun action(block: suspend () -> Unit) {
        if (sending || !online) return
        sending = true
        error = ""
        scope.launch {
            try {
                block()
            } catch (e: Exception) {
                ensureActive()
                error = GatewayRepository.formatException(e)
            } finally {
                sending = false
            }
        }
    }

    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) action {
            val prepared = withContext(Dispatchers.IO) {
                viewModel.readAndCompressAttachment(context.contentResolver, uri)
            }
            check(device == viewModel.activeGateway.value?.deviceId)
            val path = repository.stageChatAttachment(hostId, prepared.first, prepared.second)
            files = files + path
        }
    }
    val speech = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        result.data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)?.firstOrNull()?.let { draft += it }
    }

    // Retain both ids through an uncertain acknowledgement. Explicit retries
    // are safe even if the host has already accepted the prompt.
    var pendingChat by rememberSaveable { mutableStateOf("") }
    var pendingMessage by rememberSaveable { mutableStateOf("") }
    var pendingBody by rememberSaveable { mutableStateOf("") }
    fun send() {
        val trimmed = draft.trim()
        if (files.isEmpty() && trimmed.equals("/model", ignoreCase = true)) {
            draft = ""
            showCommands = false
            sheet = "Agent 与模型"
            return
        }
        if (files.isEmpty() && trimmed.startsWith("/model ", ignoreCase = true)) {
            val query = trimmed.drop(7).trim()
            if (query.isNotEmpty()) {
                val matched = models.find { it.first.equals(query, ignoreCase = true) || it.second.equals(query, ignoreCase = true) }
                    ?: models.find { it.first.contains(query, ignoreCase = true) || it.second.contains(query, ignoreCase = true) }
                model = matched?.first ?: query
                draft = ""
                showCommands = false
                sheet = "Agent 与模型"
                return
            }
        }
        showCommands = false
        action {
            val body = request("send").put("projectId", projectId).put("provider", provider)
                .put("plan", plan).put("model", model.ifBlank { null }).put("text", draft)
                .put("attachments", JSONArray(files))
            val fingerprint = hostId + body.toString()
            if (pendingBody != fingerprint || pendingChat.isBlank()) {
                pendingChat = id.ifEmpty { UUID.randomUUID().toString() }
                pendingMessage = UUID.randomUUID().toString()
                pendingBody = fingerprint
            }
            repository.agent(hostId, body.put("id", pendingChat).put("messageId", pendingMessage))
            id = pendingChat
            transcript = transcript.copy(busy = true, messageId = pendingMessage)
            pendingChat = ""
            pendingMessage = ""
            pendingBody = ""
            files = emptyList()
            draft = ""
            retry++
            val prefs = withContext(Dispatchers.IO) { context.getSharedPreferences(preferences, Context.MODE_PRIVATE) }
            prefs.edit().putString("host", hostId).putString("project", projectId).putString("provider", provider).apply()
        }
    }

    val canSend = connected && !sending && loaded && project != null &&
        (available?.contains(provider) != false) && (draft.isNotBlank() || files.isNotEmpty())
    val subtitle = listOfNotNull(host?.name, project?.name, branch.ifBlank { null }).joinToString(" · ")
    val colors = MaterialTheme.colorScheme
    Surface(color = colors.background) {
        Column(
            Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().imePadding().padding(horizontal = 14.dp),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.fillMaxWidth().padding(vertical = 6.dp)) {
                FilledTonalIconButton(onClick = back, colors = IconButtonDefaults.filledTonalIconButtonColors(
                    containerColor = colors.surfaceContainerHigh, contentColor = colors.onSurface,
                )) {
                    Icon(if (fresh) Icons.Rounded.Close else Icons.AutoMirrored.Rounded.KeyboardArrowLeft, "返回对话列表")
                }
                Column(Modifier.weight(1f).padding(horizontal = 10.dp)) {
                    if (!fresh) {
                        Text(title.ifBlank { "对话" }, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium)
                        Text(subtitle, maxLines = 1, overflow = TextOverflow.Ellipsis,
                            style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                    }
                }
                if (!fresh && loaded) Box {
                    FilledTonalIconButton(
                        onClick = { menu = true },
                        colors = IconButtonDefaults.filledTonalIconButtonColors(
                            containerColor = colors.surfaceContainerHigh, contentColor = colors.onSurface,
                        ),
                    ) { Icon(Icons.Rounded.MoreVert, "对话选项") }
                    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                        DropdownMenuItem(
                            text = { Text(agentName(provider) + " · " + model.ifBlank { "默认模型" }) },
                            enabled = !busy && !sending, onClick = {
                                menu = false
                                sheet = "Agent 与模型"
                            },
                        )
                        DropdownMenuItem(
                            text = { Text("执行权限") }, enabled = !busy && !sending,
                            onClick = { menu = false; sheet = "执行权限" },
                        )
                        DropdownMenuItem(
                            text = { Text("删除对话", color = colors.error) }, enabled = online && !busy && !sending,
                            onClick = { menu = false; confirmDelete = true },
                        )
                    }
                }
            }
            if (fresh) {
                Column(
                    Modifier.fillMaxWidth().weight(1f), verticalArrangement = Arrangement.Center,
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    Text("✦", style = TextStyle(fontSize = 68.sp, brush = Brush.linearGradient(listOf(colors.primary, colors.tertiary))))
                    Text("今天想做些什么？", style = MaterialTheme.typography.headlineSmall)
                }
            } else {
                Box(Modifier.fillMaxWidth().weight(1f)) {
                    LazyColumn(
                        state = list, modifier = Modifier.fillMaxSize(),
                        verticalArrangement = Arrangement.spacedBy(6.dp), contentPadding = PaddingValues(vertical = 14.dp),
                    ) {
                        items(blocks, key = { it.first.index }, contentType = { it.first.kind }) {
                            ChatRow(it, busy && it == blocks.lastOrNull())
                        }
                    }
                    if (list.canScrollForward && blocks.isNotEmpty()) {
                        FilledTonalIconButton(
                            modifier = Modifier.align(Alignment.BottomEnd).padding(8.dp),
                            onClick = { list.requestScrollToItem(blocks.lastIndex, 1000000) },
                        ) { Icon(Icons.Rounded.ArrowDownward, "回到最新消息") }
                    }
                }
                if (busy && transcript.permission == null) {
                    Row(Modifier.fillMaxWidth().padding(vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                        Text("  " + agentName(provider) + " 正在处理…", style = MaterialTheme.typography.labelMedium)
                    }
                }
            }
            transcript.permission?.let { ask ->
                Surface(shape = RoundedCornerShape(18.dp), color = colors.secondaryContainer) {
                    Column(Modifier.fillMaxWidth().heightIn(max = 230.dp).verticalScroll(rememberScrollState()).padding(14.dp)) {
                        Text("等待你的确认", style = MaterialTheme.typography.titleMedium)
                        SelectionContainer { Text(ask.title, Modifier.padding(vertical = 8.dp)) }
                        ask.options.forEachIndexed { i, label ->
                            OutlinedButton(
                                enabled = online && !sending,
                                onClick = {
                                    action {
                                        repository.agent(hostId, request("respond", id).put("token", ask.token).put("option", i.toString()))
                                        transcript = transcript.copy(permission = null)
                                        retry++
                                    }
                                },
                            ) { Text(label) }
                        }
                    }
                }
            }
            val warning = when {
                !online -> "连接已断开，恢复后将自动同步"
                !connected && host != null -> "主机未连接"
                error.isNotEmpty() -> error
                syncError.isNotEmpty() -> syncError
                available?.contains(provider) == false -> "主机上未找到 " + agentName(provider) + "，请先安装并登录"
                !fresh && loaded && project == null -> "项目不在当前主机列表中，无法继续发送"
                else -> ""
            }
            if (warning.isNotBlank()) Row(verticalAlignment = Alignment.CenterVertically) {
                Text(warning, Modifier.weight(1f).heightIn(max = 96.dp).verticalScroll(rememberScrollState()),
                    color = colors.error, style = MaterialTheme.typography.bodySmall)
                if (online && !connected && host != null) {
                    TextButton(onClick = { viewModel.reconnectHost(hostId) }) { Text("重连") }
                } else if (error.isNotEmpty()) {
                    IconButton(onClick = { error = "" }) { Icon(Icons.Rounded.Close, "关闭提示") }
                }
            }

            if (fresh) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    val canSwitch = files.isEmpty() && !sending
                    Selector(host?.name ?: "选择主机", Modifier.weight(1f), canSwitch) { sheet = "主机" }
                    val label = listOfNotNull(project?.name, branch.ifBlank { null }).joinToString(" · ")
                    Selector(label.ifBlank { "选择项目" }, Modifier.weight(1.3f), canSwitch) { sheet = "项目" }
                }
            }
            val slashQuery = slashCommandQuery(draft)
            val commandSheetVisible = !busy && !sending && (showCommands || slashQuery != null)
            val visibleCommands = remember(commands, slashQuery) {
                filterSlashCommands(commands, slashQuery.orEmpty())
            }
            if (commandSheetVisible) {
                Surface(
                    shape = RoundedCornerShape(18.dp),
                    color = colors.surfaceContainer,
                    border = BorderStroke(1.dp, colors.outlineVariant),
                    modifier = Modifier.fillMaxWidth().padding(bottom = 6.dp),
                ) {
                    LazyColumn(
                        modifier = Modifier.fillMaxWidth().heightIn(max = 220.dp),
                        contentPadding = PaddingValues(vertical = 6.dp),
                    ) {
                        if (visibleCommands.isEmpty()) {
                            item {
                                Text(
                                    "未找到匹配的斜杠命令",
                                    color = colors.onSurfaceVariant,
                                    style = MaterialTheme.typography.bodySmall,
                                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                                )
                            }
                        } else {
                            items(visibleCommands, key = { it.name }) { cmd ->
                                Column(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clickable {
                                            showCommands = false
                                            if (cmd.name.equals("model", ignoreCase = true)) {
                                                draft = ""
                                                sheet = "Agent 与模型"
                                            } else {
                                                draft = applySlashCommandSelection(cmd)
                                            }
                                        }
                                        .padding(horizontal = 14.dp, vertical = 9.dp),
                                    verticalArrangement = Arrangement.spacedBy(2.dp),
                                ) {
                                    Row(
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Text(
                                            "/${cmd.name}",
                                            color = colors.primary,
                                            fontFamily = FontFamily.Monospace,
                                            fontWeight = FontWeight.SemiBold,
                                            style = MaterialTheme.typography.bodyMedium,
                                        )
                                        if (cmd.hint.isNotEmpty()) {
                                            Text(
                                                cmd.hint,
                                                color = colors.onSurfaceVariant,
                                                fontFamily = FontFamily.Monospace,
                                                style = MaterialTheme.typography.labelSmall,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis,
                                                modifier = Modifier.weight(1f, fill = false),
                                            )
                                        }
                                        if (cmd.scope == "skill") {
                                            Text(
                                                "Skill",
                                                color = colors.tertiary,
                                                style = MaterialTheme.typography.labelSmall,
                                            )
                                        }
                                    }
                                    if (cmd.description.isNotEmpty()) {
                                        Text(
                                            cmd.description,
                                            color = colors.onSurfaceVariant,
                                            style = MaterialTheme.typography.bodySmall,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                            }
                        }
                        if (provider == "agy" && commands.none { it.scope != "local" }) {
                            item {
                                Text(
                                    "发送首条消息后将自动同步 Antigravity 全部命令",
                                    color = colors.onSurfaceVariant,
                                    style = MaterialTheme.typography.labelSmall,
                                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
                                )
                            }
                        }
                    }
                }
            }
            Surface(
                shape = RoundedCornerShape(26.dp), color = colors.surfaceContainerLow,
                border = BorderStroke(1.dp, colors.outlineVariant),
                modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
            ) {
                Column(Modifier.padding(6.dp)) {
                    if (files.isNotEmpty()) Row {
                        files.forEach { path ->
                            TextButton(
                                enabled = !sending, modifier = Modifier.weight(1f),
                                onClick = { files = files - path },
                            ) {
                                Text(path.substringAfterLast('/').substringAfterLast('\\'), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                Icon(Icons.Rounded.Close, "移除附件", Modifier.size(16.dp))
                            }
                        }
                    }
                    val editor: @Composable (Modifier) -> Unit = { modifier ->
                        BasicTextField(
                            value = draft,
                            onValueChange = {
                                draft = it
                                if (slashCommandQuery(it) == null) showCommands = false
                            },
                            enabled = !sending,
                            maxLines = 5, textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
                            cursorBrush = SolidColor(colors.primary),
                            modifier = modifier.padding(horizontal = if (fresh) 12.dp else 4.dp, vertical = 10.dp)
                                .semantics { contentDescription = "对话输入" },
                            decorationBox = { input ->
                                Box {
                                    if (draft.isEmpty()) Text(if (fresh) "描述你的任务，或输入 / 使用命令…" else "继续提问，或输入 / 使用命令", color = colors.onSurfaceVariant)
                                    input()
                                }
                            },
                        )
                    }
                    if (fresh) editor(Modifier.fillMaxWidth())
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        IconButton(
                            onClick = { picker.launch(arrayOf("*/*")) },
                            enabled = files.size < 4 && connected && !sending && !busy,
                        ) { Icon(Icons.Rounded.Add, "添加图片或文件") }
                        if (!busy) {
                            IconButton(
                                onClick = {
                                    if (commandSheetVisible) {
                                        showCommands = false
                                        if (draft == "/") draft = ""
                                    } else {
                                        showCommands = true
                                    }
                                },
                                enabled = !sending,
                                modifier = Modifier.semantics { contentDescription = "斜杠命令" },
                            ) {
                                Text(
                                    "/",
                                    color = if (commandSheetVisible) colors.primary else colors.onSurfaceVariant,
                                    fontFamily = FontFamily.Monospace,
                                    fontWeight = FontWeight.Bold,
                                    fontSize = 18.sp,
                                )
                            }
                        }
                        if (fresh) {
                            val selectedModel = models.find { it.first == model }?.second ?: model.ifBlank { agentName(provider) }
                            Selector(selectedModel, Modifier.weight(1f), !sending) { sheet = "Agent 与模型" }
                            IconButton(enabled = !sending, onClick = { sheet = "执行权限" }) {
                                Icon(if (plan) Icons.Rounded.Lock else Icons.Rounded.Shield, "执行权限")
                            }
                        } else editor(Modifier.weight(1f))
                        if (draft.isEmpty() && !busy) {
                            IconButton(enabled = !sending, onClick = {
                                val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
                                    .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
                                runCatching { speech.launch(intent) }.onFailure { error = "此设备没有可用的语音输入服务" }
                            }) { Icon(Icons.Rounded.Mic, "语音输入") }
                        }
                        if (fresh || busy || sending || draft.isNotEmpty() || files.isNotEmpty()) FilledIconButton(
                            colors = IconButtonDefaults.filledIconButtonColors(containerColor = Color(0xFF326CD5), contentColor = Color.White),
                            enabled = if (busy) online && !sending else canSend,
                            onClick = {
                                if (busy) action {
                                    repository.agent(hostId, request("cancel", id).put("messageId", transcript.messageId))
                                    retry++
                                } else send()
                            },
                        ) {
                            if (sending) CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                            else if (busy) Icon(Icons.Rounded.Stop, "停止任务")
                            else Icon(Icons.Rounded.ArrowUpward, "发送")
                        }
                    }
                }
            }
        }
    }

    if (sheet.isNotEmpty()) ModalBottomSheet(onDismissRequest = { sheet = "" }) {
        LazyColumn(Modifier.fillMaxWidth().navigationBarsPadding().padding(horizontal = 20.dp)) {
            item { Text(sheet, style = MaterialTheme.typography.titleLarge, modifier = Modifier.padding(bottom = 14.dp)) }
            when (sheet) {
                "主机" -> items(targetHosts) { h ->
                    Choice(h.name, h.id == hostId) {
                        hostId = h.id
                        projectId = h.projects.first().id
                        model = ""
                        sheet = ""
                    }
                }
                "项目" -> items(host?.projects.orEmpty()) { p ->
                    Choice(p.name, p.id == projectId) { projectId = p.id; sheet = "" }
                }
                "执行权限" -> {
                    item { Choice(if (provider == "agy") "默认 · 沿用主机权限设置" else "工作区可写 · 按需审批", !plan) {
                        plan = false
                        sheet = ""
                    } }
                    item { Choice(if (provider == "agy") "规划模式" else "只读沙箱", plan) {
                        plan = true
                        sheet = ""
                    } }
                }
                else -> {
                    if (fresh) items(listOf("agy", "codex")) { name ->
                        Choice(agentName(name) + if (available?.contains(name) == false) " · 未安装" else "", name == provider) {
                            if (provider != name) {
                                models = emptyList()
                                provider = name
                                model = ""
                                plan = false
                            }
                            sheet = ""
                        }
                    }
                    item { Choice("默认模型", model.isEmpty()) { model = ""; sheet = "" } }
                    if (models.isEmpty()) item {
                        Text("首轮使用主机默认模型。连接后可从 Agent 提供的列表中选择。", color = colors.onSurfaceVariant,
                            style = MaterialTheme.typography.bodySmall, modifier = Modifier.padding(vertical = 6.dp))
                    }
                    items(models) { (key, name) ->
                        Choice(name, model == key) { model = key; sheet = "" }
                    }
                    item {
                        var override by remember(provider) { mutableStateOf(model) }
                        OutlinedTextField(
                            value = override, onValueChange = { override = it }, singleLine = true,
                            label = { Text("指定模型 ID（可选）") }, modifier = Modifier.fillMaxWidth().imePadding(),
                        )
                        TextButton(onClick = { model = override.trim(); sheet = "" }) { Text("应用") }
                    }
                }
            }
        }
    }

    if (confirmDelete) AlertDialog(
        onDismissRequest = { confirmDelete = false },
        title = { Text("删除对话？") },
        text = { Text("只删除主机上这台手机的聊天记录，保留 Agent 自己的会话和项目文件。") },
        confirmButton = {
            TextButton(onClick = {
                confirmDelete = false
                action { repository.agent(hostId, request("delete", id)); back() }
            }) { Text("删除") }
        },
        dismissButton = { TextButton(onClick = { confirmDelete = false }) { Text("取消") } },
    )
}

@Composable
private fun Choice(label: String, selected: Boolean, choose: () -> Unit) {
    TextButton(onClick = choose, modifier = Modifier.fillMaxWidth()) {
        Text(label, modifier = Modifier.weight(1f), color = MaterialTheme.colorScheme.onSurface)
        if (selected) Icon(Icons.Rounded.Check, "已选择")
    }
}

@Composable
private fun Selector(label: String, modifier: Modifier, enabled: Boolean, open: () -> Unit) {
    Surface(
        onClick = open, enabled = enabled, modifier = modifier.heightIn(min = 48.dp),
        color = MaterialTheme.colorScheme.surfaceContainer, shape = RoundedCornerShape(24.dp),
    ) {
        Row(Modifier.padding(horizontal = 10.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(label, Modifier.weight(1f), style = MaterialTheme.typography.labelLarge,
                maxLines = 1, overflow = TextOverflow.Ellipsis)
            Icon(Icons.Rounded.ExpandMore, "选择", Modifier.size(18.dp))
        }
    }
}
