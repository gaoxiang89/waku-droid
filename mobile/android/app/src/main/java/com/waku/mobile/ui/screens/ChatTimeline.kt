package com.waku.mobile.ui.screens

import androidx.compose.foundation.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.json.JSONObject

internal data class ChatItem(val index: Int, val kind: String, val text: String, val status: String, val detail: String, val at: Long = 0, val elapsed: Long? = null)
internal data class Permission(val token: String, val title: String, val options: List<String>)
internal data class Transcript(
    val revision: Long = 0,
    val items: List<ChatItem> = emptyList(),
    val permission: Permission? = null,
    val busy: Boolean = false,
    val messageId: String = "",
) {
    fun merge(data: JSONObject): Transcript {
        val revision = data.getLong("revision")
        require(revision >= this.revision)
        val rows = data.getJSONArray("items")
        val merged = if (rows.length() == 0) items else items.toMutableList().apply {
            for (v in rows.objects()) {
                val item = ChatItem(v.getInt("index"), v.getString("kind"), v.getString("text"), v.string("status"), v.string("detail"), v.optLong("at"), v.optLong("elapsed", -1).takeIf { it >= 0 })
                if (item.index == size) add(item) else this[item.index] = item
            }
        }
        val permission = data.optJSONObject("approval")?.let {
            val options = it.getJSONArray("options")
            Permission(it.getString("token"), it.getString("description"), List(options.length()) { i -> options.getString(i) })
        }
        return Transcript(revision, merged, permission, data.getBoolean("busy"), data.getJSONObject("chat").string("messageId"))
    }
}

internal data class ChatBlock(val first: ChatItem, val tools: List<ChatItem> = emptyList(), val footer: Boolean = false)

// Group only adjacent activity. User and agent text always retain their place.
internal fun groupItems(items: List<ChatItem>): List<ChatBlock> = buildList {
    var i = 0
    while (i < items.size) {
        val start = i
        val first = items[i++]
        if (first.kind == "tool") {
            while (items.getOrNull(i)?.kind == "tool") i++
            add(ChatBlock(first, items.subList(start, i)))
        } else {
            add(ChatBlock(first, footer = first.kind == "assistant" &&
                (i == items.size || items[i].kind == "user")))
        }
    }
}

@Composable
internal fun ChatRow(block: ChatBlock, busy: Boolean) {
    val item = block.first
    val colors = MaterialTheme.colorScheme
    when (item.kind) {
        "user" -> Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Row(Modifier.fillMaxWidth().padding(start = 42.dp), horizontalArrangement = Arrangement.End) {
                Surface(
                    shape = RoundedCornerShape(22.dp),
                    color = colors.surfaceContainerHigh,
                ) { SelectionContainer { Text(item.text, Modifier.padding(horizontal = 16.dp, vertical = 12.dp)) } }
            }
            item.elapsed?.let {
                Text("用时 " + maxOf(1, it / 1000) + " 秒", color = colors.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
            }
        }
        "tool" -> ActivityGroup(block.tools)
        "assistant" -> Column {
            SelectionContainer { MarkdownText(item.text) }
            if (block.footer && !busy) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    CopyButton(item.text, false)
                    if (item.at > 0) Text(
                        android.text.format.DateUtils.getRelativeTimeSpanString(
                            item.at, System.currentTimeMillis(), android.text.format.DateUtils.MINUTE_IN_MILLIS,
                        ).toString(), style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant,
                    )
                }
            }
        }
        else -> Text(item.text, color = if (item.kind == "error") colors.error else colors.onSurfaceVariant)
    }
}

@Composable
private fun ActivityGroup(tools: List<ChatItem>) {
    val color = MaterialTheme.colorScheme.onSurfaceVariant
    var expanded by remember { mutableStateOf(false) }
    val running = tools.any { it.status == "running" }
    val failed = tools.count { it.status == "failed" }
    val label = when {
        failed > 0 -> "$failed 项失败 · "
        running -> "执行中 · "
        tools.any { it.status == "stopped" } -> "已停止 · "
        tools.size > 1 -> "已使用 "
        else -> ""
    }
    val summary = remember(tools) {
        when (tools.size) {
            1 -> tools.first().text
            else -> tools.take(2).joinToString("、") { it.text.take(18) } + " 等 " + tools.size + " 项"
        }
    }
    Column {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(
                onClickLabel = if (expanded) "收起工具详情" else "展开工具详情",
            ) { expanded = !expanded },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(if (tools.size == 1) Icons.Rounded.Terminal else Icons.Rounded.Layers, null, Modifier.size(18.dp), tint = color)
            Text(label + summary, modifier = Modifier.weight(1f, fill = false), color = color,
                maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
            Icon(if (expanded) Icons.Rounded.ExpandMore else Icons.Rounded.ChevronRight, null, Modifier.size(18.dp), tint = color)
        }
        if (expanded) {
            LazyColumn(
                Modifier.fillMaxWidth().heightIn(max = 320.dp).background(
                    MaterialTheme.colorScheme.surfaceContainer, RoundedCornerShape(14.dp),
                ), contentPadding = PaddingValues(12.dp), verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                items(tools, key = { it.index }) { tool ->
                    val status = when (tool.status) {
                        "done" -> "完成"
                        "failed" -> "失败"
                        "stopped" -> "已停止"
                        else -> "执行中"
                    }
                    Text(status, color = color, style = MaterialTheme.typography.labelMedium)
                    SelectionContainer {
                        Text(listOf(tool.text, tool.detail).filter { it.isNotBlank() }.joinToString("\n"),
                            fontFamily = FontFamily.Monospace, fontSize = 13.sp)
                    }
                }
            }
        }
    }
}

@Composable
private fun CopyButton(value: String, label: Boolean) {
    val manager = LocalClipboardManager.current
    var copied by remember(value) { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            kotlinx.coroutines.delay(1500)
            copied = false
        }
    }
    val copy = {
        manager.setText(androidx.compose.ui.text.AnnotatedString(value))
        copied = true
    }
    val icon = if (copied) Icons.Rounded.Check else Icons.Rounded.ContentCopy
    val title = if (copied) "已复制" else "复制"
    if (label) TextButton(onClick = copy) {
        Icon(icon, null, Modifier.size(16.dp))
        Text(" $title")
    } else IconButton(onClick = copy) {
        Icon(icon, title, Modifier.size(19.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun CodeBlock(part: String) {
    val lang = part.substringBefore('\n', "").trim().ifEmpty { "text" }
    val code = part.substringAfter('\n', part).removeSuffix("\n")
    var fullscreen by remember { mutableStateOf(false) }
    val colors = MaterialTheme.colorScheme
    Surface(
        shape = RoundedCornerShape(14.dp), color = colors.surfaceContainerLow,
        border = BorderStroke(1.dp, colors.outlineVariant),
    ) {
        Column {
            Row(
                Modifier.fillMaxWidth().background(colors.surfaceContainerHigh).padding(start = 14.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(lang, Modifier.weight(1f), fontFamily = FontFamily.Monospace,
                    color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                CopyButton(code, true)
                IconButton(onClick = { fullscreen = true }) { Icon(Icons.Rounded.OpenInFull, "展开代码", Modifier.size(18.dp)) }
            }
            Text(code, Modifier.fillMaxWidth().padding(14.dp), fontFamily = FontFamily.Monospace, fontSize = 14.sp, lineHeight = 21.sp)
        }
    }
    if (fullscreen) Dialog(onDismissRequest = { fullscreen = false }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(Modifier.fillMaxSize()) {
            Column(Modifier.safeDrawingPadding().padding(14.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(lang, Modifier.weight(1f), maxLines = 1)
                    CopyButton(code, true)
                    IconButton(onClick = { fullscreen = false }) { Icon(Icons.Rounded.Close, "关闭代码") }
                }
                SelectionContainer {
                    Text(code, Modifier.verticalScroll(rememberScrollState()).horizontalScroll(rememberScrollState()), fontFamily = FontFamily.Monospace)
                }
            }
        }
    }
}

// Small streaming Markdown subset. Incomplete fences are valid while receiving
// tokens. Links remain selectable, without launching provider-supplied URIs.
private val inline = Regex("""\*\*([^*\n]+)\*\*|`([^`\n]+)`""")

@Composable
private fun MarkdownText(source: String) {
    val parts = remember(source) { source.split("```") }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        parts.forEachIndexed { index, part ->
            if (index % 2 == 1) {
                CodeBlock(part)
            } else if (part.isNotBlank()) {
                val accent = MaterialTheme.colorScheme.primary
                val codeBackground = MaterialTheme.colorScheme.surfaceContainerHigh
                val value = remember(part, accent, codeBackground) {
                    buildAnnotatedString {
                        part.trim().lineSequence().forEachIndexed { n, line ->
                            if (n > 0) append('\n')
                            val heading = line.takeWhile { it == '#' }.length
                            val title = heading in 1..6 && line.getOrNull(heading) == ' '
                            if (title) pushStyle(SpanStyle(fontWeight = FontWeight.Bold, fontSize = 19.sp))
                            val body = when {
                                title -> line.drop(heading + 1)
                                line.startsWith("- ") -> "• " + line.drop(2)
                                else -> line
                            }
                            var start = 0
                            inline.findAll(body).forEach { m ->
                                append(body.substring(start, m.range.first))
                                if (m.groups[1] != null) {
                                    withStyle(SpanStyle(fontWeight = FontWeight.Bold)) { append(m.groupValues[1]) }
                                } else {
                                    withStyle(SpanStyle(fontFamily = FontFamily.Monospace, color = accent, background = codeBackground)) { append(m.groupValues[2]) }
                                }
                                start = m.range.last + 1
                            }
                            append(body.substring(start))
                            if (title) pop()
                        }
                    }
                }
                Text(value, style = MaterialTheme.typography.bodyLarge.copy(fontSize = 17.sp, lineHeight = 27.sp))
            }
        }
    }
}
