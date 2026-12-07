package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class OverlayStateTest {
    private val base = OverlayState.start("fillwords", null, 1_000)

    private fun ev(name: String, vararg fields: Pair<String, Any?>): Map<String, Any?> =
        mapOf<String, Any?>("event" to name, "ts" to 1L, "seq" to 0L) + fields

    @Test
    fun startIsRunningAndStarting() {
        assertEquals("Starting", base.action)
        assertEquals(OverlayIndicator.RUNNING, base.indicator)
        assertEquals(0L, base.levelsDone)
        assertNull(base.levelLabel)
        assertEquals(1_000L, base.startedAtElapsedMs)
        // A zero or negative target means "no target", like --target-level 0.
        assertNull(OverlayState.start("b", 0, 0).targetLevel)
        assertEquals(50L, OverlayState.start("b", 50, 0).targetLevel)
    }

    @Test
    fun startedPlays() {
        val s = base.onEvent(ev("started", "protocol" to 1L, "bot" to "fillwords", "max_levels" to null))
        assertEquals("Playing", s.action)
        assertEquals(OverlayIndicator.RUNNING, s.indicator)
        assertEquals(0L, s.levelsDone)
        assertNull(s.levelLabel)
        val withLabel = base.onEvent(ev("started", "label" to "41", "level" to 0L))
        assertEquals("41", withLabel.levelLabel)
        assertEquals(0L, withLabel.levelsDone)
    }

    @Test
    fun levelDoneTracksCountAndLabel() {
        val s = base.onEvent(ev("level_done", "level" to 3L, "label" to " 412 ", "duration_ms" to 41000L))
        assertEquals(3L, s.levelsDone)
        assertEquals("412", s.levelLabel)
        assertEquals("Playing", s.action)
        assertEquals(OverlayIndicator.RUNNING, s.indicator)
        // No `level`: counts up. A null label keeps the last known one.
        val next = s.onEvent(ev("level_done", "label" to null))
        assertEquals(4L, next.levelsDone)
        assertEquals("412", next.levelLabel)
        // Labels are capped.
        val long = base.onEvent(ev("level_done", "level" to 1L, "label" to "x".repeat(40)))
        assertEquals(24, long.levelLabel!!.length)
        assertTrue(long.levelLabel!!.endsWith("…"))
    }

    @Test
    fun levelDoneRecoversFromWarning() {
        val stuck = base.onEvent(ev("stuck", "stage" to "solve"))
        assertEquals(OverlayIndicator.WARNING, stuck.indicator)
        val back = stuck.onEvent(ev("level_done", "level" to 1L, "label" to "7"))
        assertEquals(OverlayIndicator.RUNNING, back.indicator)
        assertEquals("Playing", back.action)
    }

    @Test
    fun adClosed() {
        val s = base.onEvent(ev("ad_closed", "activity" to "com.x.Ad", "elapsed_ms" to 30000L))
        assertEquals("Closed ad", s.action)
        assertEquals(OverlayIndicator.RUNNING, s.indicator)
    }

    @Test
    fun warningsAreConcise() {
        val u = base.onEvent(ev("unknown_recorded", "reason" to "unknown_screen", "path" to "/x.png", "detail" to "d"))
        assertEquals("Unknown: unknown_screen", u.action)
        assertEquals(OverlayIndicator.WARNING, u.indicator)

        val st = base.onEvent(ev("stuck", "stage" to "solve", "reason" to "no change"))
        assertEquals("Stuck: solve", st.action)
        val stReason = base.onEvent(ev("stuck", "reason" to "no change"))
        assertEquals("Stuck: no change", stReason.action)
        assertEquals("Stuck", base.onEvent(ev("stuck")).action)

        val e = base.onEvent(ev("error", "code" to "target_level_unavailable", "message" to "m", "fatal" to true))
        assertEquals("Error: target_level_unavailable", e.action)
        assertEquals(OverlayIndicator.WARNING, e.indicator)

        val longReason = base.onEvent(ev("unknown_recorded", "reason" to "a".repeat(80)))
        assertEquals(OverlayState.MAX_ACTION, longReason.action.length)
        assertTrue(longReason.action.startsWith("Unknown: aaa"))
        assertTrue(longReason.action.endsWith("…"))
    }

    @Test
    fun finishedIsIdle() {
        val s = base.onEvent(ev("level_done", "level" to 2L, "label" to "9"))
            .onEvent(ev("finished", "exit_code" to 0L, "outcome" to "ok", "levels" to 2L))
        assertEquals("Finished (ok)", s.action)
        assertEquals(OverlayIndicator.IDLE, s.indicator)
        assertEquals(2L, s.levelsDone)
        assertEquals("9", s.levelLabel)
        assertEquals("Finished (?)", base.onEvent(ev("finished")).action)
    }

    @Test
    fun customEventsShowActionStatusOrStage() {
        val warn = base.onEvent(ev("stuck", "stage" to "solve"))
        val a = warn.onEvent(ev("my_progress", "action" to "Solving board", "stage" to "ignored"))
        assertEquals("Solving board", a.action)
        // Custom events do not change the light.
        assertEquals(OverlayIndicator.WARNING, a.indicator)
        assertEquals("Waiting for ad", base.onEvent(ev("x", "status" to "Waiting\nfor ad")).action)
        assertEquals("menu", base.onEvent(ev("x", "stage" to "menu")).action)
        val long = base.onEvent(ev("x", "action" to "b".repeat(100)))
        assertEquals(OverlayState.MAX_ACTION, long.action.length)
        // Nothing displayable (or a non-string field): unchanged.
        assertSame(base, base.onEvent(ev("x", "foo" to 1L)))
        assertSame(base, base.onEvent(ev("x", "action" to 5L)))
        assertSame(base, base.onEvent(ev("x", "action" to "   ")))
        assertSame(base, base.onEvent(mapOf("ts" to 1L)))
    }

    @Test
    fun formatLevel() {
        fun s(label: String?, done: Long, target: Long?) = base.copy(levelLabel = label, levelsDone = done, targetLevel = target)
        assertEquals("Lv 42 / 50", s("42", 3, 50).formatLevel())
        assertEquals("Lv 42 / 50", s("42", 0, 50).formatLevel())
        assertEquals("Lv 42 (3 done)", s("42", 3, null).formatLevel())
        assertEquals("Lv 42 (3 done)", s("42", 3, 0).formatLevel())
        assertEquals("Lv 42", s("42", 0, null).formatLevel())
        assertEquals("3 done", s(null, 3, null).formatLevel())
        assertEquals("3 done", s(null, 3, 50).formatLevel())
        assertEquals("Lv --", s(null, 0, null).formatLevel())
        assertEquals("Lv --", s(null, 0, 50).formatLevel())
    }

    @Test
    fun formatElapsed() {
        assertEquals("00:00", OverlayState.formatElapsed(0))
        assertEquals("00:00", OverlayState.formatElapsed(999))
        assertEquals("04:18", OverlayState.formatElapsed(258_000))
        assertEquals("59:59", OverlayState.formatElapsed(3_599_999))
        assertEquals("1:00:00", OverlayState.formatElapsed(3_600_000))
        assertEquals("1:05:09", OverlayState.formatElapsed(3_909_000))
        assertEquals("12:00:01", OverlayState.formatElapsed(43_201_000))
        assertEquals("00:00", OverlayState.formatElapsed(-5_000))
    }

    @Test
    fun parsedContractStreamDrivesThePanel() {
        val lines = listOf(
            """{"event":"started","ts":1765000000000,"seq":0,"protocol":1,"bot":"fillwords","version":"1.4.0","max_levels":25,"pid":4120}""",
            """{"event":"level_done","ts":1765000041000,"seq":1,"level":1,"label":"412","duration_ms":41000}""",
            """{"event":"ad_closed","ts":1765000075500,"seq":2,"activity":"a","elapsed_ms":31500}""",
            """{"event":"unknown_recorded","ts":1765000090000,"seq":3,"reason":"unknown_screen","path":"p","detail":"d"}""",
            """{"event":"finished","ts":1765003600000,"seq":4,"exit_code":0,"outcome":"ok","levels":1,"duration_ms":3600000,"report":null}""",
        )
        var s = OverlayState.start("fillwords", 420, 0)
        val seen = mutableListOf<String>()
        for (l in lines) {
            s = s.onEvent(Runner.parseEvent(l)!!)
            seen += "${s.action}|${s.formatLevel()}|${s.indicator}"
        }
        assertEquals(
            listOf(
                "Playing|Lv --|RUNNING",
                "Playing|Lv 412 / 420|RUNNING",
                "Closed ad|Lv 412 / 420|RUNNING",
                "Unknown: unknown_screen|Lv 412 / 420|WARNING",
                "Finished (ok)|Lv 412 / 420|IDLE",
            ),
            seen,
        )
    }
}
