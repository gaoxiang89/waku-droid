package com.waku.mobile

import android.app.Application
import com.waku.mobile.ui.screens.SlashCommandOption
import com.waku.mobile.ui.screens.Transcript
import com.waku.mobile.ui.screens.ChatItem
import com.waku.mobile.ui.screens.applySlashCommandSelection
import com.waku.mobile.ui.screens.filterSlashCommands
import com.waku.mobile.ui.screens.groupItems
import com.waku.mobile.ui.screens.mergeSlashCommands
import com.waku.mobile.ui.screens.parseSlashCommands
import com.waku.mobile.ui.screens.request
import com.waku.mobile.ui.screens.slashCommandQuery
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class ChatTest {
    @Test
    fun toolsCollapseOnlyUntilTheNextMessage() {
        val rows = listOf("user", "tool", "tool", "assistant", "tool", "assistant", "user")
            .mapIndexed { i, kind -> ChatItem(i, kind, "row $i", "", "") }
        val blocks = groupItems(rows)
        assertEquals(listOf(0, 1, 3, 4, 5, 6), blocks.map { it.first.index })
        assertEquals(2, blocks[1].tools.size)
        assertFalse(blocks[2].footer)
        assertTrue(blocks[4].footer)
    }

    @Test
    fun mergeReplaysAndApprovalChangesWithoutDuplicatingMessages() {
        val initial = JSONObject("""{"revision":2,"busy":true,"chat":{"messageId":"m"},
            "items":[{"kind":"user","index":0,"text":"你好"},{"kind":"assistant","index":1,"text":"好"}]}""")
        val first = Transcript().merge(initial)
        val replay = first.merge(initial)
        assertEquals(first, replay)
        val update = JSONObject("""{"revision":4,"busy":true,"chat":{"messageId":"m"},
            "items":[{"kind":"assistant","index":1,"text":"好的"},{"kind":"tool","index":2,"text":"test","status":"running"}],
            "approval":{"token":"r","description":"test","options":["allow","deny"]}}""")
        val waiting = first.merge(update)
        assertEquals(3, waiting.items.size)
        assertEquals("好的", waiting.items[1].text)
        assertEquals(listOf("allow","deny"), waiting.permission?.options)
        val completed = waiting.merge(JSONObject("""{"revision":5,"busy":false,"chat":{"messageId":"m"},
            "items":[{"kind":"tool","index":2,"text":"test","status":"done"}]}"""))
        assertNull(completed.permission)
        assertFalse(completed.busy)
        assertEquals("done", completed.items.last().status)
        assertThrows(IllegalArgumentException::class.java) { completed.merge(initial) }
    }

    @Test
    fun listRequestOmitsIdAndHasNoProjectPathOrCredentials() {
        assertEquals("""{"action":"list"}""", request("list").toString())
        assertEquals("abc", request("read","abc").getString("id"))
    }

    @Test
    fun slashCommandsParseMergeFilterAndApplyCleanly() {
        val parsed = parseSlashCommands(
            JSONArray(
                """[
                    {"name":"/plan","description":"Plan first","hint":"<task>","scope":"builtin"},
                    {"name":"PLAN","description":"duplicate"},
                    {"name":"bad name","description":"ignored"},
                    {"name":"deploy-check","description":"Check deploy","scope":"skill"}
                ]""",
            ),
        )
        assertEquals(listOf("plan", "deploy-check"), parsed.map { it.name })
        val mergedCodex = mergeSlashCommands("codex", parsed)
        assertEquals(listOf("plan", "deploy-check", "compact", "review", "model"), mergedCodex.map { it.name })
        val mergedAgy = mergeSlashCommands("agy", parsed)
        assertEquals(listOf("plan", "deploy-check", "model"), mergedAgy.map { it.name })

        assertEquals("", slashCommandQuery("/"))
        assertEquals("pl", slashCommandQuery("/pl"))
        assertNull(slashCommandQuery("/plan foo"))
        assertNull(slashCommandQuery("hello /plan"))

        val filtered = filterSlashCommands(mergedCodex, "pl")
        assertEquals(listOf("plan", "deploy-check"), filtered.map { it.name })
        assertEquals("/compact", applySlashCommandSelection(SlashCommandOption("compact")))
        assertEquals("/plan ", applySlashCommandSelection(SlashCommandOption("plan", hint = "<task>")))
    }
}
