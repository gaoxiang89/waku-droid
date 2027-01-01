package com.waku.mobile.ui.screens

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.waku.mobile.data.GatewayRepository
import com.waku.mobile.data.HostFilter
import com.waku.mobile.ui.AppViewModel
import kotlinx.coroutines.*
import org.json.JSONArray
import org.json.JSONObject
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobileHostSummary

internal fun request(action: String, id: String? = null): JSONObject =
    JSONObject().put("action", action).put("id", id)

internal fun JSONArray.objects() = List(length()) { getJSONObject(it) }
internal fun JSONObject.string(key: String) = if (isNull(key)) "" else optString(key)
internal fun agentName(id: String) = if (id == "agy") "Antigravity" else "Codex"

internal fun MobileHostSummary.matches(filter: HostFilter): Boolean =
    allowed && (filter == HostFilter.ALL || kind.name == filter.name)

private data class ChatRow(
    val host: MobileHostSummary,
    val id: String,
    val title: String,
    val subtitle: String,
    val updated: Long,
    val busy: Boolean,
    val attention: Boolean,
)

private suspend fun fetchChats(repository: GatewayRepository, host: MobileHostSummary): List<ChatRow> {
    val data = repository.agent(host.id, request("list"))
    return withContext(Dispatchers.Default) {
        data.getJSONArray("chats").objects().map { chat ->
            val project = host.projects.find { it.id == chat.getString("projectId") }
            ChatRow(
                host, chat.getString("id"), chat.getString("title"),
                listOfNotNull(agentName(chat.getString("provider")), host.name, project?.name).joinToString(" · "),
                chat.getLong("updated"), chat.optBoolean("busy"), chat.optBoolean("attention"),
            )
        }
    }
}

@Composable
internal fun ChatList(
    viewModel: AppViewModel,
    hosts: List<MobileHostSummary>,
    filter: HostFilter,
    refreshing: Boolean,
    onChat: (String, String) -> Unit,
) {
    val owner = LocalLifecycleOwner.current
    val gateway by viewModel.activeGateway.collectAsStateWithLifecycle()
    val connection by viewModel.connectionState.collectAsStateWithLifecycle()
    val targets = remember(hosts, filter) { hosts.filter { it.matches(filter) } }
    var rows by remember(gateway?.deviceId, filter) { mutableStateOf<List<ChatRow>>(emptyList()) }
    var failures by remember(gateway?.deviceId, filter) { mutableStateOf(emptyList<String>()) }
    var loading by remember(gateway?.deviceId, filter) { mutableStateOf(true) }
    LaunchedEffect(owner, gateway?.deviceId, targets, connection, refreshing) {
        if (connection !is ConnectionState.Online || refreshing) return@LaunchedEffect
        owner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            do {
                val results = targets.filter { it.state == MobileHostConnectionState.CONNECTED }.map { host ->
                    async { host to runCatching { fetchChats(viewModel.repository, host) } }
                }.awaitAll()
                ensureActive()
                failures = results.mapNotNull { (host, result) ->
                    result.exceptionOrNull()?.let { host.name + " · " + GatewayRepository.formatException(it) }
                }
                rows = results.flatMap { it.second.getOrDefault(emptyList()) }
                    .sortedWith(compareByDescending<ChatRow> { it.attention }.thenByDescending { it.updated })
                loading = false
                if (rows.none { it.busy }) break
                delay(2500)
            } while (isActive)
        }
    }
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 100.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        items(failures) { Text(it, color = MaterialTheme.colorScheme.error) }
        items(targets.filter { it.state != MobileHostConnectionState.CONNECTED }, key = { it.id }) { host ->
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(host.name + " · 未连接", Modifier.weight(1f))
                TextButton(onClick = { viewModel.reconnectHost(host.id) }) { Text("重新连接") }
            }
        }
        if (rows.isEmpty() && failures.isEmpty()) {
            item {
                Column(
                    Modifier.fillParentMaxWidth().padding(top = 84.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("✦", style = MaterialTheme.typography.displayMedium, color = MaterialTheme.colorScheme.primary)
                    Text(
                        when {
                            loading -> "正在加载对话…"
                            targets.none { it.projects.isNotEmpty() } -> "请先在电脑上打开项目"
                            else -> "点 ＋ 开始新对话"
                        },
                        style = MaterialTheme.typography.titleMedium,
                    )
                    Text("Antigravity  ·  Codex", color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        }
        items(rows, key = { it.host.id + "/" + it.id }) { row ->
            Surface(
                onClick = { onChat(row.host.id, row.id) },
                shape = RoundedCornerShape(20.dp),
                color = MaterialTheme.colorScheme.surfaceContainer,
            ) {
                Column(Modifier.fillMaxWidth().padding(17.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (row.busy) Text(
                        if (row.attention) "等待你的确认" else "执行中",
                        style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary,
                    )
                    Text(row.title, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Text(row.subtitle, color = MaterialTheme.colorScheme.onSurfaceVariant,
                        style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}
