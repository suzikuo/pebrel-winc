package io.github.kuddev.pebrel.mobile.connection

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class DesktopTabGroupsTest {
    @Test
    fun parsesTabGroupsAndTabGroupIds() {
        val snapshot = JSONObject()
            .put("process_id", 10L)
            .put("windows", JSONArray().put(
                JSONObject()
                    .put("id", 7L)
                    .put("tab_groups", JSONArray()
                        .put(JSONObject().put("id", 1L).put("name", "Backend").put("color", "blue").put("collapsed", false))
                        .put(JSONObject().put("id", 2L).put("name", "Docs").put("collapsed", true)))
                    .put("tabs", JSONArray()
                        .put(JSONObject()
                            .put("tab_id", "0123456789abcdef0123456789abcdef")
                            .put("group_id", 1L)
                            .put("index", 0)
                            .put("label", "api")
                            .put("kind", "shell")
                            .put("active", true)
                            .put("panes", JSONArray()))
                        .put(JSONObject()
                            .put("tab_id", "abcdef0123456789abcdef0123456789")
                            .put("index", 1)
                            .put("label", "scratch")
                            .put("kind", "shell")
                            .put("active", false)
                            .put("panes", JSONArray())))
            ))

        val groups = parseDesktopTabGroups(snapshot)
        assertEquals(2, groups.size)
        assertEquals(DesktopTabGroup(7L, 1L, "Backend", "blue", false), groups[0])
        assertEquals(DesktopTabGroup(7L, 2L, "Docs", null, true), groups[1])

        val tabs = parseDesktopTabs(snapshot)
        assertEquals(2, tabs.size)
        assertEquals(1L, tabs[0].groupId)
        assertNull(tabs[1].groupId)
    }

    @Test
    fun handlesLegacySnapshotWithoutTabGroups() {
        val snapshot = JSONObject()
            .put("process_id", 10L)
            .put("windows", JSONArray().put(
                JSONObject()
                    .put("id", 1L)
                    .put("tabs", JSONArray())
            ))
        assertEquals(emptyList<DesktopTabGroup>(), parseDesktopTabGroups(snapshot))
    }
}
