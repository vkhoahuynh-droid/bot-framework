package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File

class StoreTest {
    private fun err(block: () -> Any?): String = try {
        block(); fail("expected an error"); ""
    } catch (e: ManagerException) {
        e.text
    }

    @Test
    fun syncInstallsVerifiesAndSwitchesAtomically() {
        val t = tempDir("store")
        val store = Store(t, "0.1.0")
        val src = FakeSource()
        val bot = botConfig()
        assertEquals(SyncOutcome.NoRelease, store.sync(bot, Channel.STABLE, src))
        Releases4Test.publish(src, "fillwords", "0.2.0-beta.1", true, "2026-12-06T00:00:00Z")
        assertEquals(SyncOutcome.NoRelease, store.sync(bot, Channel.STABLE, src))
        assertEquals(SyncOutcome.Installed("0.2.0-beta.1", null), store.sync(bot, Channel.BETA, src))
        val inst = store.installed("fillwords", Channel.BETA)
        assertEquals("fillwords-0.2.0-beta.1-android-aarch64", inst.exe.name)
        assertEquals(listOf("--injector-jar"), inst.assets.map { it.first })
        assertFalse("the Windows exe is never downloaded: ${src.downloads}", src.downloads.any { it.contains("windows") })
        assertFalse(File(store.botDir("fillwords"), "staging").exists())

        src.downloads.clear()
        assertEquals(SyncOutcome.UpToDate("0.2.0-beta.1"), store.sync(bot, Channel.BETA, src))
        assertEquals(listOf("bot.json"), src.downloads.toList())

        Releases4Test.publish(src, "fillwords", "0.2.0-beta.2", true, "2026-12-07T00:00:00Z")
        assertEquals(SyncOutcome.Installed("0.2.0-beta.2", "0.2.0-beta.1"), store.sync(bot, Channel.BETA, src))
        val beta = store.loadState("fillwords").channels.getValue("beta")
        assertEquals("0.2.0-beta.2" to "0.2.0-beta.1", beta.current to beta.previous)
        assertEquals("v0.2.0-beta.2", beta.tag)
        assertTrue(beta.health is Health.Pending)
        assertFalse(File(store.botDir("fillwords"), "state.json.tmp").exists())

        Releases4Test.publish(src, "fillwords", "0.2.0-beta.3", true, "2026-12-08T00:00:00Z")
        store.sync(bot, Channel.BETA, src)
        assertEquals(listOf("0.2.0-beta.2", "0.2.0-beta.3"), store.versionsOnDisk("fillwords"))
    }

    @Test
    fun tamperedDownloadsAreRejectedAndNothingSwitches() {
        val t = tempDir("tamper")
        val store = Store(t, "0.1.0")
        val src = FakeSource()
        val bot = botConfig()
        Releases4Test.publish(src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z")
        store.sync(bot, Channel.STABLE, src)
        Releases4Test.publish(src, "fillwords", "1.1.0", false, "2026-12-02T00:00:00Z")
        src.setBlob("v1.1.0", "fillwords-1.1.0-android-aarch64", "elf 1.1.X".toByteArray()) // same size
        assertTrue(err { store.sync(bot, Channel.STABLE, src) }.contains("SHA-256"))
        assertEquals("1.0.0", store.installed("fillwords", Channel.STABLE).version)
        assertFalse(store.versionDir("fillwords", "1.1.0").exists())
        assertFalse(File(store.botDir("fillwords"), "staging").exists())

        src.setBlob("v1.1.0", "fillwords-1.1.0-android-aarch64", "elf 1.1.0 and more".toByteArray())
        assertTrue(err { store.sync(bot, Channel.STABLE, src) }.contains("larger"))
        src.setBlob("v1.1.0", "fillwords-inject-1.1.0.jar", "jar 1.1.X".toByteArray())
        assertEquals("1.0.0", store.installed("fillwords", Channel.STABLE).version)

        // Tampering on disk after install is caught by verification.
        val exe = File(store.versionDir("fillwords", "1.0.0"), "fillwords-1.0.0-android-aarch64")
        exe.writeText("elf 1.0.X")
        assertTrue(err { store.installed("fillwords", Channel.STABLE) }.contains("SHA-256"))
    }

    @Test
    fun hostileOrForeignManifestsAreRejected() {
        val t = tempDir("hostile")
        val store = Store(t, "0.1.0")
        val bot = botConfig()
        val src = FakeSource()
        val files = Releases4Test.files("fillwords", "1.0.0").toMutableList()
        val m = Json.parseObject(files[0].second.toString(Charsets.UTF_8)).toMutableMap()
        @Suppress("UNCHECKED_CAST")
        val platforms = (m["platforms"] as Map<String, Map<String, Any?>>).toMutableMap()
        platforms["android-local"] = platforms.getValue("android-local") + ("file" to "../../evil")
        m["platforms"] = platforms
        files[0] = "bot.json" to Json.stringify(m).toByteArray()
        src.add("v1.0.0", false, "2026-12-01T00:00:00Z", files)
        assertTrue(err { store.sync(bot, Channel.STABLE, src) }.contains("bare file name"))
        assertFalse(File(t, "evil").exists())

        val other = FakeSource().also { Releases4Test.publish(it, "otherbot", "1.0.0", false, "2026-12-01T00:00:00Z") }
        assertTrue(err { store.sync(bot, Channel.STABLE, other) }.contains("otherbot"))

        val older = Store(t, "0.0.9")
        val ok = FakeSource().also { Releases4Test.publish(it, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z") }
        assertTrue(err { older.sync(bot, Channel.STABLE, ok) }.contains("needs manager"))
        assertTrue(store.loadState("fillwords").channels.isEmpty())

        // A release whose android-local build only supports a Windows-like arch is refused.
        val win = FakeSource()
        val wf = Releases4Test.files("fillwords", "1.0.0").toMutableList()
        wf[0] = "bot.json" to wf[0].second.toString(Charsets.UTF_8).replace("\"aarch64\"", "\"mips\"").toByteArray()
        win.add("v1.0.0", false, "2026-12-01T00:00:00Z", wf)
        assertTrue(err { store.sync(bot, Channel.STABLE, win) }.contains("arch"))
    }

    @Test
    fun rollbackSwapsAndReverifiesPrevious() {
        val t = tempDir("rollback")
        val store = Store(t, "0.1.0")
        val src = FakeSource()
        val bot = botConfig()
        assertTrue(err { store.rollback("fillwords", Channel.STABLE) }.contains("no stable install"))
        Releases4Test.publish(src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z")
        store.sync(bot, Channel.STABLE, src)
        assertTrue(err { store.rollback("fillwords", Channel.STABLE) }.contains("no previous"))
        Releases4Test.publish(src, "fillwords", "1.1.0", false, "2026-12-02T00:00:00Z")
        store.sync(bot, Channel.STABLE, src)
        assertEquals("1.1.0" to "1.0.0", store.rollback("fillwords", Channel.STABLE))
        assertEquals("1.0.0", store.installed("fillwords", Channel.STABLE).version)
        assertEquals("1.0.0" to "1.1.0", store.rollback("fillwords", Channel.STABLE))
        File(store.versionDir("fillwords", "1.0.0"), "fillwords-1.0.0-android-aarch64").writeText("elf 1.0.X")
        assertTrue(err { store.rollback("fillwords", Channel.STABLE) }.contains("SHA-256"))
        assertEquals("1.1.0", store.installed("fillwords", Channel.STABLE).version)
    }

    private fun record(version: String, outcome: String) = RunRecord(
        "r", "fillwords", version, "stable", "D", 1, 2, 1, 0, outcome, null, 0, emptyMap(), 0, emptyList(), true, null, 0, null,
        emptyMap(), emptyList(), emptyList(), "", null, false, emptyList(),
    )

    @Test
    fun verdicts() {
        val cfg = HealthCheckConfig()
        fun v(r: RunRecord) = HealthGate.verdict(cfg, r)
        assertEquals(Verdict.Ok, v(record("1.0.0", "ok")))
        for (o in listOf("error", "bad_args", "stuck")) assertTrue(o, v(record("1.0.0", o)) is Verdict.Fail)
        for (o in listOf("device", "cancelled", "unsupported_game", "root_required", "spawn_error")) assertEquals(o, Verdict.Neutral, v(record("1.0.0", o)))
        val t = record("1.0.0", "timeout").copy(timeout = "stall", levelsDone = 3)
        assertTrue("a stall fails", v(t) is Verdict.Fail)
        assertEquals("a productive wall timeout is healthy", Verdict.Ok, v(t.copy(timeout = "wall")))
        assertTrue(v(t.copy(timeout = "wall", levelsDone = 0)) is Verdict.Fail)
        assertTrue(v(record("1.0.0", "ok").copy(protocolWarnings = listOf("no finished event"))).let { it is Verdict.Fail && it.reason.contains("protocol") })
        assertTrue("violations are bot bugs", v(record("1.0.0", "device").copy(protocolWarnings = listOf("x"))) is Verdict.Fail)
        assertEquals(Verdict.Neutral, v(record("1.0.0", "spawn_error").copy(protocolWarnings = listOf("cannot start"))))
    }

    private fun twoVersions(t: File, health: HealthCheckConfig = HealthCheckConfig()): Triple<Store, FakeSource, BotConfig> {
        val store = Store(t, "0.1.0", health)
        val src = FakeSource()
        val bot = botConfig()
        Releases4Test.publish(src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z")
        store.sync(bot, Channel.STABLE, src)
        Releases4Test.publish(src, "fillwords", "1.1.0", false, "2026-12-02T00:00:00Z")
        store.sync(bot, Channel.STABLE, src)
        return Triple(store, src, bot)
    }

    private val failV = Verdict.Fail("outcome error")

    @Test
    fun healthGatePromotesAfterCleanRuns() {
        val (store, _, _) = twoVersions(tempDir("health-ok"), HealthCheckConfig(minSuccessRuns = 2))
        fun r(v: Verdict) = store.recordRun("fillwords", Channel.STABLE, "1.1.0", v)
        assertEquals(HealthEvent.Counted(0, 1), r(failV))
        assertEquals(HealthEvent.NotTracked, r(Verdict.Neutral))
        assertEquals("a success resets the failure streak", HealthEvent.Counted(1, 0), r(Verdict.Ok))
        assertEquals(HealthEvent.Promoted, r(Verdict.Ok))
        assertEquals(Health.Healthy, store.loadState("fillwords").channels.getValue("stable").health)
        assertEquals(HealthEvent.NotTracked, r(failV))
        assertEquals(HealthEvent.NotTracked, r(failV))
        assertEquals("1.1.0", store.loadState("fillwords").channels.getValue("stable").current)
        assertEquals(HealthEvent.NotTracked, store.recordRun("fillwords", Channel.STABLE, "1.0.0", failV))
    }

    @Test
    fun repeatedFailuresRollBackQuarantineAndSyncSkips() {
        val (store, src, bot) = twoVersions(tempDir("health-rollback"))
        fun r(v: Verdict) = store.recordRun("fillwords", Channel.STABLE, "1.1.0", v)
        assertTrue(r(failV) is HealthEvent.Counted)
        assertEquals(HealthEvent.NotTracked, r(Verdict.Neutral))
        assertEquals(HealthEvent.RolledBack("1.1.0", "1.0.0"), r(failV))
        val ch = store.loadState("fillwords").channels.getValue("stable")
        assertEquals("1.0.0" to "1.1.0", ch.current to ch.previous)
        assertEquals(Health.Healthy, ch.health)
        assertEquals(listOf("1.1.0"), ch.quarantined.map { it.version })
        assertTrue(ch.quarantined[0].reason.contains("2 consecutive"))
        assertEquals(SyncOutcome.Quarantined("1.1.0"), store.sync(bot, Channel.STABLE, src))
        assertEquals("1.0.0", store.installed("fillwords", Channel.STABLE).version)
        Releases4Test.publish(src, "fillwords", "1.2.0", false, "2026-12-03T00:00:00Z")
        assertEquals(SyncOutcome.Installed("1.2.0", "1.0.0"), store.sync(bot, Channel.STABLE, src))
        val after = store.loadState("fillwords").channels.getValue("stable")
        assertTrue(after.quarantined.isEmpty())
        assertTrue(after.health is Health.Pending)
    }

    @Test
    fun unquarantineLetsSyncInstallAgain() {
        val (store, src, bot) = twoVersions(tempDir("unq"))
        repeat(2) { store.recordRun("fillwords", Channel.STABLE, "1.1.0", failV) }
        assertEquals(emptyList<String>(), store.unquarantine("fillwords", Channel.STABLE, "9.9.9"))
        assertEquals(listOf("1.1.0"), store.unquarantine("fillwords", Channel.STABLE, null))
        assertEquals(SyncOutcome.Installed("1.1.0", "1.0.0"), store.sync(bot, Channel.STABLE, src))
    }

    @Test
    fun noPreviousCannotRollBackAndDisabledGateTracksNothing() {
        val t = tempDir("noprev")
        val store = Store(t, "0.1.0")
        val src = FakeSource().also { Releases4Test.publish(it, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z") }
        store.sync(botConfig(), Channel.STABLE, src)
        store.recordRun("fillwords", Channel.STABLE, "1.0.0", failV)
        val e = store.recordRun("fillwords", Channel.STABLE, "1.0.0", failV)
        assertTrue(e is HealthEvent.CannotRollBack && e.reason.contains("no previous"))
        assertEquals(Health.Pending(0, 2, (store.loadState("fillwords").channels.getValue("stable").health as Health.Pending).installedTs),
            store.loadState("fillwords").channels.getValue("stable").health)
        val off = Store(tempDir("off"), "0.1.0", HealthCheckConfig(enabled = false))
        off.sync(botConfig(), Channel.STABLE, src)
        assertEquals(Health.Healthy, off.loadState("fillwords").channels.getValue("stable").health)
        assertEquals(HealthEvent.NotTracked, off.recordRun("fillwords", Channel.STABLE, "1.0.0", failV))
    }

    @Test
    fun windowsManagerStateFilesLoadAndRoundTrip() {
        val t = tempDir("compat")
        val store = Store(t, "0.1.0")
        val p = File(store.botDir("fillwords"), "state.json")
        p.parentFile!!.mkdirs()
        p.writeText("""{"bot":"fillwords","channels":{"beta":{"current":"0.2.0-beta.1","previous":null,"tag":"v0.2.0-beta.1","updated_ts":5}}}""")
        val s = store.loadState("fillwords")
        val beta = s.channels.getValue("beta")
        assertEquals("0.2.0-beta.1", beta.current)
        assertEquals(Health.Healthy, beta.health)
        assertTrue(beta.quarantined.isEmpty())
        assertEquals(s, BotState.fromJson(Json.parseObject(Json.pretty(s)), "fillwords"))
        p.writeText("""{"bot":"fillwords","channels":{"stable":{"current":"1.1.0","previous":"1.0.0","tag":null,"updated_ts":5,
            "health":{"state":"pending","consecutive_ok":1,"consecutive_fail":0,"installed_ts":9},
            "quarantined":[{"version":"1.0.1","reason":"x","ts":3}]}}}""")
        val st = store.loadState("fillwords").channels.getValue("stable")
        assertEquals(Health.Pending(1, 0, 9), st.health)
        assertEquals("1.0.1", st.quarantined.single().version)
        assertEquals("pending", (Json.parseObject(Json.stringify(st.health)))["state"])
    }

    @Test
    fun channelsAreIndependent() {
        val t = tempDir("channels")
        val store = Store(t, "0.1.0")
        val src = FakeSource()
        Releases4Test.publish(src, "fillwords", "1.0.0", false, "2026-12-01T00:00:00Z")
        Releases4Test.publish(src, "fillwords", "1.1.0-beta.1", true, "2026-12-02T00:00:00Z")
        store.sync(botConfig(), Channel.STABLE, src)
        store.sync(botConfig(), Channel.BETA, src)
        assertEquals("1.0.0", store.installed("fillwords", Channel.STABLE).version)
        assertEquals("1.1.0-beta.1", store.installed("fillwords", Channel.BETA).version)
        store.gc("fillwords")
        assertEquals(listOf("1.0.0", "1.1.0-beta.1"), store.versionsOnDisk("fillwords"))
    }
}
