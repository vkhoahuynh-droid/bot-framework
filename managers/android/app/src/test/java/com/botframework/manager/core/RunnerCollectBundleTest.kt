package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import java.util.zip.ZipInputStream

class RunnerTest {
    private fun spec(dir: File, maxRunMs: Long = 30_000, stallMs: Long = 30_000) = RunSpec("/x/bot", listOf("--device", "local"), File(dir, "run"), maxRunMs, stallMs)

    private fun run(dir: File, p: BotProcess, maxRunMs: Long = 30_000, stallMs: Long = 30_000, cancel: AtomicBoolean = AtomicBoolean(false)) =
        Runner.run(spec(dir, maxRunMs, stallMs), { p }, cancel)

    @Test
    fun parsesEventsAndCapturesStderr() {
        val t = tempDir("runner-ok")
        val lines = mutableListOf<String>()
        val p = FakeProcess(listOf(
            """{"event":"started","ts":1,"seq":0,"protocol":1,"bot":"fake","version":"1.0.0"}""",
            """{"event":"level_done","ts":2,"seq":1,"level":1,"label":"7","duration_ms":10}""",
            """{"event":"level_done","ts":3,"seq":2,"level":2,"label":"8","duration_ms":10}""",
            """{"event":"ad_closed","ts":4,"seq":3,"activity":"x","elapsed_ms":5}""",
            """{"event":"some_future_event","ts":5,"seq":4}""",
            """{"event":"finished","ts":6,"seq":5,"exit_code":0,"outcome":"ok","levels":2,"duration_ms":5,"report":null}""",
        ), exit = 0, stderrText = "[bot] starting local\n")
        val r = Runner.run(spec(t), { p }, AtomicBoolean(false)) { line, _ -> lines += line }
        assertEquals(Stop.EXITED, r.stop)
        assertEquals(0 to "ok", r.exitCode to r.outcome)
        assertEquals(2L, r.levels)
        assertEquals(2L, r.eventCounts["level_done"])
        assertEquals(1L, r.eventCounts["some_future_event"])
        assertTrue(r.protocolWarnings.toString(), r.protocolWarnings.isEmpty())
        assertEquals("fake", r.started?.str("bot"))
        assertEquals(6, File(t, "run/events.jsonl").readLines().size)
        assertEquals(6, lines.size)
        assertTrue(File(t, "run/stderr.log").readText().contains("[bot] starting local"))
    }

    @Test
    fun exitCodesMapToContractNames() {
        for ((code, name) in listOf(4 to "stuck", 5 to "unsupported_game", 101 to "error", 3 to "device", 6 to "root_required", 2 to "bad_args")) {
            val t = tempDir("codes$code")
            val p = FakeProcess(listOf(
                """{"event":"error","ts":1,"seq":0,"code":"x","message":"m","fatal":true}""",
                """{"event":"finished","ts":2,"seq":1,"exit_code":$code,"outcome":"$name","levels":0,"duration_ms":1,"report":null}""",
            ), exit = code)
            val r = run(t, p)
            assertEquals(code to name, r.exitCode to r.outcome)
            assertTrue("$code: ${r.protocolWarnings}", r.protocolWarnings.isEmpty())
        }
    }

    @Test
    fun protocolViolationsAreReported() {
        val t = tempDir("proto")
        val r = run(t, FakeProcess(listOf("hello from a println", """{"event":"finished","ts":1,"seq":0,"exit_code":0}""", """{"event":"finished","ts":1,"seq":1,"exit_code":0}"""), exit = 1))
        assertEquals("error", r.outcome)
        assertEquals(1L, r.invalidLines)
        val w = r.protocolWarnings.joinToString(" | ")
        assertTrue(w, w.contains("first event is finished"))
        assertTrue(w, w.contains("differs from the process exit code"))
        assertTrue(w, w.contains("more than one finished"))
        assertTrue(w, w.contains("not JSON events"))
        val none = run(tempDir("proto2"), FakeProcess(emptyList(), exit = 0))
        assertTrue(none.protocolWarnings.containsAll(listOf("no events on stdout", "no finished event")))
    }

    @Test
    fun stallWatchdogKillsTheProcessTree() {
        val t = tempDir("stall")
        val p = FakeProcess(listOf("""{"event":"started","ts":1,"seq":0}"""), exit = null)
        val begin = System.nanoTime()
        val r = run(t, p, maxRunMs = 60_000, stallMs = 600)
        assertEquals(Stop.STALL_TIMEOUT, r.stop)
        assertEquals("timeout", r.outcome)
        assertTrue(p.killed.get())
        assertTrue((System.nanoTime() - begin) / 1_000_000 < 10_000)
        assertTrue("no protocol check after a kill", r.protocolWarnings.isEmpty())
    }

    @Test
    fun stuckAndErrorEventsAreNotProgress() {
        val t = tempDir("stuck")
        val p = FakeProcess(listOf("""{"event":"stuck","ts":1,"seq":0,"stage":"x","reason":"y","elapsed_ms":1,"attempts":1}"""), exit = null, lineDelayMs = 100, repeatForever = true)
        val r = run(t, p, maxRunMs = 60_000, stallMs = 700)
        assertEquals(Stop.STALL_TIMEOUT, r.stop)
    }

    @Test
    fun wallWatchdogStopsABotThatKeepsProgressing() {
        val t = tempDir("wall")
        val p = FakeProcess(listOf("""{"event":"level_done","ts":1,"seq":0,"level":1}"""), exit = null, lineDelayMs = 100, repeatForever = true)
        val r = run(t, p, maxRunMs = 900, stallMs = 600)
        assertEquals(Stop.WALL_TIMEOUT, r.stop)
        assertEquals("timeout", r.outcome)
        assertTrue((r.eventCounts["level_done"] ?: 0) >= 2)
    }

    @Test
    fun cancelAndSpawnFailure() {
        val t = tempDir("cancel")
        val p = FakeProcess(emptyList(), exit = null)
        val r = run(t, p, cancel = AtomicBoolean(true))
        assertEquals(Stop.CANCELLED to "cancelled", r.stop to r.outcome)
        assertTrue(p.killed.get())
        val s = Runner.run(spec(tempDir("spawn")), { throw ManagerException("su: not found") }, AtomicBoolean(false))
        assertEquals(Stop.SPAWN_FAILED to "spawn_error", s.stop to s.outcome)
        assertTrue(s.protocolWarnings.single().contains("su: not found"))
    }
}

class CollectTest {
    private fun result(outcome: String, stop: Stop, levels: Long) =
        RunResult(stop, 0, outcome, 1000, 5000, emptyMap(), 0, levels, null, null, emptyList())

    private fun ctx(t: File, runId: String) = RunContext(runId, "fillwords", "0.2.0-beta.1", "beta", "Test Phone", File(t, "runs/$runId"))

    @Test
    fun collectsUnknownsFailureScreensAndHistory() {
        val t = tempDir("collect")
        val c = Collector(File(t, "data"))
        val cx = ctx(t, "r1")
        File(cx.runDir, "unknown").mkdirs()
        File(cx.runDir, "unknown/1765000090000_unknown_screen.png").writeText("png")
        File(cx.runDir, "unknown/index.log").writeText("log")
        File(cx.runDir, "last_stuck.png").writeText("png")
        File(cx.runDir, "report.json").writeText("""{"outcome":"stuck","levels_done":3,"errors_total":2,"unknowns":{"unknown_screen":1,"board_not_in_pack":2},
            "errors":[{"code":"w","message":"warn","fatal":false},{"code":"stuck","message":"no progress","fatal":true}]}""")
        File(cx.runDir, "events.jsonl").writeText("{}\n")
        val rec = c.collect(cx, result("stuck", Stop.EXITED, 2))
        assertTrue(rec.reportPresent)
        assertEquals("stuck", rec.reportOutcome)
        assertEquals(3L, rec.levelsDone)
        assertEquals(2L, rec.errorsTotal)
        assertEquals("stuck: no progress", rec.fatalError)
        assertEquals(2L, rec.unknowns["board_not_in_pack"])
        assertEquals(listOf("board_not_in_pack", "unknown_screen"), rec.newUnknownReasons)
        assertTrue(rec.needsTriage && "outcome stuck" in rec.triageReasons)
        val dest = File(rec.collectedDir!!)
        assertTrue(dest.path.replace('\\', '/').endsWith("collected/unknowns/fillwords/r1"))
        for (f in listOf("unknown/1765000090000_unknown_screen.png", "unknown/index.log", "last_stuck.png", "report.json", "events.jsonl", "index.json")) {
            assertTrue(f, File(dest, f).isFile)
        }

        val cx2 = ctx(t, "r2")
        File(cx2.runDir, "unknown").mkdirs()
        File(cx2.runDir, "unknown/1765000099999_unknown_screen.png").writeText("png")
        val rec2 = c.collect(cx2, result("ok", Stop.EXITED, 5))
        assertFalse(rec2.reportPresent)
        assertTrue(rec2.newUnknownReasons.isEmpty())
        assertFalse(rec2.triageReasons.toString(), rec2.needsTriage)
        assertEquals(listOf("unknown/1765000099999_unknown_screen.png"), rec2.collectedFiles)

        val rec3 = c.collect(ctx(t, "r3"), result("ok", Stop.EXITED, 1))
        assertNull(rec3.collectedDir)
        assertEquals(listOf("r1", "r2", "r3"), c.history(10).map { it.runId })
        assertEquals(rec, c.history(10)[0])
        assertEquals(1, c.history(1).size)
        // The JSON line uses the Windows manager's snake_case keys.
        val line = Json.parseObject(c.historyPath.readLines()[0])
        assertTrue(line.keys.containsAll(listOf("run_id", "needs_triage", "triage_reasons", "auto_rolled_back", "protocol_warnings")))
    }

    @Test
    fun triageRules() {
        val t = tempDir("triage-rules")
        val c = Collector(File(t, "data"))
        val cases = listOf(
            result("ok", Stop.EXITED, 3) to false,
            result("device", Stop.EXITED, 0) to false,
            result("root_required", Stop.EXITED, 0) to false,
            result("cancelled", Stop.CANCELLED, 0) to false,
            result("timeout", Stop.WALL_TIMEOUT, 4) to false,
            result("timeout", Stop.WALL_TIMEOUT, 0) to true,
            result("timeout", Stop.STALL_TIMEOUT, 4) to true,
            result("error", Stop.EXITED, 0) to true,
            result("spawn_error", Stop.SPAWN_FAILED, 0) to true,
            result("unsupported_game", Stop.EXITED, 0) to true,
        )
        cases.forEachIndexed { i, (r, expected) ->
            val rec = c.collect(ctx(t, "t$i"), r)
            assertEquals("${r.outcome} ${r.stop}: ${rec.triageReasons}", expected, rec.needsTriage)
        }
        assertTrue(c.collect(ctx(t, "p"), result("ok", Stop.EXITED, 1).copy(protocolWarnings = listOf("no finished event"))).needsTriage)
    }

    @Test
    fun reasonNames() {
        assertEquals("unknown_screen", Collector.reasonFromFileName("1765000090000_unknown_screen.png"))
        assertNull(Collector.reasonFromFileName("index.log"))
        assertNull(Collector.reasonFromFileName("abc_x.png"))
    }
}

class BundleTest {
    /** Independent reader: java.util.zip checks the local headers and CRCs. */
    private fun readZip(b: ByteArray): List<Pair<String, ByteArray>> {
        val out = mutableListOf<Pair<String, ByteArray>>()
        ZipInputStream(ByteArrayInputStream(b)).use { z ->
            while (true) {
                val e = z.nextEntry ?: break
                out += e.name to z.readBytes()
            }
        }
        return out
    }

    @Test
    fun crc32CheckValue() {
        assertEquals(0xCBF43926L, Bundles.crc32("123456789".toByteArray()))
    }

    @Test
    fun scrubsTheTokenAndTokenShapes() {
        val text = "auth $TOKEN and github_pat_11ABCDEFG0123456789_abcdefghij and ghp_short"
        val out = Bundles.scrub(text.toByteArray(), listOf(TOKEN), true).toString(Charsets.UTF_8)
        assertFalse(out.contains(TOKEN))
        assertFalse(out.contains("github_pat_11"))
        assertTrue("short strings are not tokens", out.contains("ghp_short"))
        assertEquals(2, Regex("\\[REDACTED]").findAll(out).count())
        val bin = byteArrayOf(0x89.toByte(), 'P'.code.toByte()) + TOKEN.toByteArray() + "ghp_aaaaaaaaaaaaaaaaaaaaaaaa".toByteArray()
        val b = Bundles.scrub(bin, listOf(TOKEN), false).toString(Charsets.ISO_8859_1)
        assertFalse(b.contains(TOKEN))
        assertTrue("binary files lose only the exact token", b.endsWith("ghp_aaaaaaaaaaaaaaaaaaaaaaaa"))
    }

    private fun runDir(t: File): File {
        val d = File(t, "r1")
        File(d, "unknown").mkdirs()
        File(d, "nested/deep").mkdirs()
        File(d, "nested/x.txt").writeText("not bundled")
        File(d, "index.json").writeText("""{"run_id":"r1"}""")
        File(d, "report.json").writeText("""{"outcome":"stuck"}""")
        File(d, "events.jsonl").writeText("{\"event\":\"started\"}\n")
        File(d, "last_stuck.png").writeBytes(byteArrayOf(0x89.toByte()) + "PNG stuck".toByteArray())
        File(d, "unknown/index.log").writeText("1 unknown_screen\n")
        File(d, "unknown/1765000090000_unknown_screen.png").writeBytes(byteArrayOf(0x89.toByte()) + "PNG unk".toByteArray())
        return d
    }

    @Test
    fun bundlesAreDeterministicOrderedAndScrubbed() {
        val t = tempDir("bundle")
        val d = runDir(t)
        File(d, "stderr.log").writeText("[gh] using $TOKEN\n[bot] fine\n")
        val record = """{"run_id":"r1","note":"$TOKEN"}""".toByteArray()
        val a = Bundles.build(d, record, listOf(TOKEN), 1L shl 20)
        val b = Bundles.build(d, record, listOf(TOKEN), 1L shl 20)
        assertEquals("same input, same bytes", a, b)
        assertEquals(Util.sha256Hex(a.bytes), a.sha256)
        val expected = listOf(
            "record.json", "bundle.json", "index.json", "report.json", "events.jsonl", "stderr.log",
            "last_stuck.png", "unknown/index.log", "unknown/1765000090000_unknown_screen.png",
        )
        assertEquals(expected, a.entries)
        assertTrue(a.omitted.isEmpty() && a.truncated.isEmpty())
        val files = readZip(a.bytes)
        assertEquals(expected, files.map { it.first })
        for ((name, data) in files) assertFalse("$name leaks the token", String(data, Charsets.ISO_8859_1).contains(TOKEN))
        assertEquals("[gh] using [REDACTED]\n[bot] fine\n", String(files.first { it.first == "stderr.log" }.second))
        val summary = Json.parseObject(String(files[1].second))
        assertEquals(7, summary.list("files")!!.size)
        assertEquals(listOf("record.json", "bundle.json"), Bundles.build(null, "{}".toByteArray(), emptyList(), 1L shl 20).entries)
    }

    @Test
    fun sizeCapTruncatesLogsAndOmitsScreens() {
        val t = tempDir("bundle-cap")
        val d = runDir(t)
        val log = StringBuilder()
        var i = 0
        while (log.length < 200 * 1024) log.append("[bot] line ${i++} $TOKEN\n")
        log.append("[bot] THE END\n")
        File(d, "stderr.log").writeText(log.toString())
        File(d, "last_error.png").writeBytes(ByteArray(150 * 1024) { 7 })
        val cap = 96L * 1024
        val b = Bundles.build(d, "{}".toByteArray(), listOf(TOKEN), cap)
        assertTrue(b.bytes.size <= cap)
        assertEquals(listOf("stderr.log"), b.truncated)
        assertTrue(b.omitted.toString(), "last_error.png" in b.omitted)
        val files = readZip(b.bytes)
        val stderr = String(files.first { it.first == "stderr.log" }.second)
        assertTrue(stderr.startsWith("[bot-manager: truncated"))
        assertTrue("the tail is kept", stderr.endsWith("[bot] THE END\n"))
        assertFalse(stderr.contains(TOKEN))
        assertTrue(files.any { it.first == "unknown/index.log" })
        val summary = Json.parseObject(String(files[1].second))
        @Suppress("UNCHECKED_CAST")
        assertEquals("over max_bundle_bytes", (summary.list("omitted")!![0] as Map<String, Any?>)["reason"])
        try {
            Bundles.build(d, ByteArray(70 * 1024) { 'x'.code.toByte() }, emptyList(), 64L * 1024)
            org.junit.Assert.fail("too small")
        } catch (e: ManagerException) {
            assertTrue(e.text.contains("too small"))
        }
    }
}
