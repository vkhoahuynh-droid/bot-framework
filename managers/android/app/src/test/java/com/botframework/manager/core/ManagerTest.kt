package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

/** End to end on the JVM: sync -> gates -> staging -> run -> pull -> collect -> health gate -> triage. */
class ManagerTest {
    private val started = """{"event":"started","ts":1,"seq":0,"protocol":1,"bot":"fillwords","version":"1.0.0"}"""
    private fun finished(code: Int, outcome: String) = """{"event":"finished","ts":9,"seq":9,"exit_code":$code,"outcome":"$outcome","levels":1,"duration_ms":5,"report":null}"""

    /** A bot that writes report.json and an unknown screen into its --artifacts dir, then exits. */
    private fun bot(code: Int, outcome: String, unknown: String? = null): (LaunchSpec, File) -> BotProcess = { spec, dir ->
        FakeProcess(listOf(started, """{"event":"level_done","ts":2,"seq":1,"level":1,"label":"1","duration_ms":1}""", finished(code, outcome)), exit = code) {
            val artifacts = File(dir.path) // the --artifacts value maps to this local folder
            artifacts.mkdirs()
            File(artifacts, "report.json").writeText("""{"outcome":"$outcome","levels_done":1,"errors_total":0,"unknowns":{}}""")
            if (unknown != null) {
                File(artifacts, "unknown").mkdirs()
                File(artifacts, "unknown/1765000090000_$unknown.png").writeText("png")
            }
            assertTrue(spec.args.contains("--artifacts"))
        }
    }

    private class Env(name: String, launch: (LaunchSpec, File) -> BotProcess, val backend: BackendKind = BackendKind.ROOT, shells: List<String> = listOf("su", "shizuku")) {
        val dir = tempDir(name)
        val src = FakeSource()
        val gh = FakeGitHub()
        val device = LocalDevice(File(dir, "device"), backend, launch)
        var launcher = launch
        val logs = mutableListOf<String>()
        val shellsDeclared = shells
        val cfg = ManagerConfig(
            bots = listOf(botConfig(persistent = "--level-pack-dir").copy(targetLevel = 331)),
            fixLoop = FixLoopConfig(enabled = true, diagnosticsRepo = "o/diag"),
            maxLevels = 3,
        )
        val mgr = Manager(
            File(dir, "data"), cfg, src, gh, listOf(TOKEN),
            { _, _ -> Backend(device, if (backend == BackendKind.ROOT) "/system/xbin/mu_bak" else null) },
            FakeDevice(), log = { logs += it },
        )

        fun publish(version: String, date: String) =
            src.add("v$version", false, date, Releases4Test.files("fillwords", version, shells = shellsDeclared))
    }

    @Test
    fun rootRunStagesVerifiedBinariesRunsUnderSuAndCollects() {
        val e = Env("mgr-root", bot(0, "ok", unknown = "unknown_screen"))
        e.publish("1.0.0", "2026-12-01T00:00:00Z")
        assertTrue(e.mgr.sync().single().third)
        val records = e.mgr.runOnce(null, AtomicBoolean(false))
        val r = records.single()
        assertEquals("ok", r.outcome)
        assertEquals("Test Phone", r.device)
        assertEquals(listOf("new unknown reasons: unknown_screen"), r.triageReasons)
        // The executable and the jar were staged under /data/local/tmp/bot-manager and verified.
        val bin = e.device.local("/data/local/tmp/bot-manager/fillwords/1.0.0/fillwords-1.0.0-android-aarch64")
        assertEquals("elf 1.0.0", bin.readText())
        assertTrue(e.device.local("/data/local/tmp/bot-manager/fillwords/1.0.0/fillwords-inject-1.0.0.jar").isFile)
        // Remote run folder removed after the pull; evidence kept locally and collected.
        assertFalse(e.device.local(RemoteLayout.runDir("fillwords", r.runId)).exists())
        val local = File(r.runDir)
        assertTrue(File(local, "report.json").isFile && File(local, "events.jsonl").isFile && File(local, "unknown/1765000090000_unknown_screen.png").isFile)
        assertTrue(File(r.collectedDir!!, "unknown/1765000090000_unknown_screen.png").isFile)
        // Fix loop ran after the pass: a new unknown reason opened an issue.
        assertEquals(1, e.gh.issues.size)
        // Health gate promoted the version after a clean run.
        assertEquals(Health.Healthy, e.mgr.store.loadState("fillwords").channels.getValue("stable").health)

        // Second run: staged files already match, so nothing is written again.
        val writtenBefore = e.device.written.count { it.contains("/fillwords/1.0.0/") }
        e.mgr.runOnce(null, AtomicBoolean(false))
        assertEquals(writtenBefore, e.device.written.count { it.contains("/fillwords/1.0.0/") })
        // A tampered staged binary is replaced before the next run.
        bin.writeText("evil 1.0")
        e.mgr.runOnce(null, AtomicBoolean(false))
        assertEquals("elf 1.0.0", bin.readText())
    }

    @Test
    fun preparedArgsUseSuWithoutDirectAndShimForShizuku() {
        val e = Env("mgr-args", bot(0, "ok"))
        e.publish("1.0.0", "2026-12-01T00:00:00Z")
        e.mgr.sync()
        val p = e.mgr.prepare(Backend(e.device, "/system/xbin/mu_bak")).single() as Prepared.Run
        assertEquals(ShellChoice.Su("/system/xbin/mu_bak"), p.shell)
        var seen: LaunchSpec? = null
        val e2 = Env("mgr-shizuku", { spec, dir -> seen = spec; bot(0, "ok")(spec, dir) }, backend = BackendKind.SHIZUKU)
        e2.publish("1.0.0", "2026-12-01T00:00:00Z")
        e2.mgr.sync()
        e2.mgr.runOnce(null, AtomicBoolean(false))
        val args = seen!!.args
        assertEquals(listOf("--shell", "shizuku", "--rish", RemoteLayout.RISH_SHIM), args.subList(args.indexOf("--shell"), args.indexOf("--shell") + 4))
        assertEquals("3", args[args.indexOf("--max-levels") + 1])
        assertEquals("331", args[args.indexOf("--target-level") + 1])
        assertEquals(RemoteLayout.persistentDir("fillwords"), args[args.indexOf("--level-pack-dir") + 1])
        assertTrue(args[args.indexOf("--injector-jar") + 1].startsWith(RemoteLayout.BASE + "/fillwords/1.0.0/"))
        assertTrue(e2.device.local(RemoteLayout.RISH_SHIM).readText().contains("exec /system/bin/sh"))
        assertTrue(seen!!.program.startsWith(RemoteLayout.BASE))

        // A root-required bot is skipped on Shizuku; an untested game version is skipped unless allowed.
        val e3 = Env("mgr-gates", bot(0, "ok"), backend = BackendKind.SHIZUKU)
        e3.src.add("v1.0.0", false, "2026-12-01T00:00:00Z", Releases4Test.files("fillwords", "1.0.0", root = "required"))
        e3.mgr.sync()
        val skip = e3.mgr.prepare(Backend(e3.device, null)).single()
        assertTrue(skip is Prepared.Skip && skip.reason.contains("requires root"))
    }

    @Test
    fun repeatedFailuresAutoRollBackQuarantineAndTriage() {
        val e = Env("mgr-rollback", bot(0, "ok"))
        e.publish("1.0.0", "2026-12-01T00:00:00Z")
        e.mgr.sync()
        e.mgr.runOnce(null, AtomicBoolean(false)) // 1.0.0 becomes healthy
        e.publish("1.1.0", "2026-12-02T00:00:00Z")
        e.mgr.sync()
        // Same data dir and releases, but now the bot gets stuck every run.
        val broken = Manager(
            File(e.dir, "data"), e.cfg, e.src, e.gh, listOf(TOKEN),
            { _, _ -> Backend(LocalDevice(File(e.dir, "device"), BackendKind.ROOT, bot(4, "stuck")), "su") },
            FakeDevice(),
        )
        val first = broken.runOnce(null, AtomicBoolean(false)).single()
        assertEquals("stuck", first.outcome)
        assertFalse(first.autoRolledBack)
        val second = broken.runOnce(null, AtomicBoolean(false)).single()
        assertTrue(second.autoRolledBack)
        assertEquals("1.1.0" to "1.0.0", second.rolledBackFrom to second.rolledBackTo)
        assertTrue(second.triageReasons.contains("auto-rolled back 1.1.0 -> 1.0.0"))
        val ch = broken.store.loadState("fillwords").channels.getValue("stable")
        assertEquals("1.0.0", ch.current)
        assertEquals(listOf("1.1.0"), ch.quarantined.map { it.version })
        assertEquals(SyncOutcome.Quarantined("1.1.0"), broken.store.sync(e.cfg.bots[0], Channel.STABLE, e.src))
        // Both failures share one fingerprint: one issue, plus a comment announcing the rollback.
        assertEquals(1, e.gh.issues.size)
        assertTrue(e.gh.comments.any { it.third.contains("Auto-rollback") })
    }

    @Test
    fun diagnosticsClientIsWiredToBundleUploadsOnly() {
        val e = Env("mgr-diag-token", bot(0, "ok", unknown = "unknown_screen"))
        e.publish("1.0.0", "2026-12-01T00:00:00Z")
        val diag = FakeGitHub()
        val mgr = Manager(
            File(e.dir, "data"), e.cfg, e.src, e.gh, listOf(TOKEN, "github_pat_DIAGdiagDIAGdiagDIAGdiag0123"),
            { _, _ -> Backend(e.device, "/system/xbin/mu_bak") },
            FakeDevice(), diagnosticsGithub = diag,
        )
        mgr.sync()
        mgr.runOnce(null, AtomicBoolean(false))
        assertEquals("o/diag", diag.uploads.single().first)
        assertTrue(e.gh.uploads.isEmpty() && e.gh.drafts.isEmpty())
        assertEquals(1, e.gh.issues.size)
        assertTrue(diag.issues.isEmpty())
    }

    @Test
    fun spawnFailuresAndNoBackendAreHandled() {
        val e = Env("mgr-spawn", { _, _ -> throw ManagerException("cannot start su") })
        e.publish("1.0.0", "2026-12-01T00:00:00Z")
        e.mgr.sync()
        val r = e.mgr.runOnce(null, AtomicBoolean(false)).single()
        assertEquals("spawn_error", r.outcome)
        assertTrue(r.needsTriage)
        assertEquals("spawn errors are neutral for the gate", true, e.mgr.store.loadState("fillwords").channels.getValue("stable").health is Health.Pending)

        val none = Manager(File(e.dir, "data2"), e.cfg, e.src, null, emptyList(), { _, _ -> null }, FakeDevice())
        none.sync()
        val logs = mutableListOf<String>()
        val n2 = Manager(File(e.dir, "data2"), e.cfg, e.src, null, emptyList(), { _, _ -> null }, FakeDevice(), log = { logs += it })
        assertTrue(n2.runOnce(null, AtomicBoolean(false)).isEmpty())
        assertTrue(logs.toString(), logs.any { it.contains("no root and no Shizuku") })
    }

    @Test
    fun syncBeforeRunInstallsNewReleasesAndNeverBlocksTheRun() {
        val e = Env("mgr-prerun", bot(0, "ok"))
        e.publish("1.0.0", "2026-12-01T00:00:00Z")
        // Nothing installed yet: the pre-run sync installs 1.0.0 and the run uses it.
        e.mgr.syncBeforeRun("fillwords")
        assertTrue(e.logs.toString(), e.logs.contains("[sync] before run: fillwords"))
        assertEquals("1.0.0", e.mgr.store.installed("fillwords", Channel.STABLE).version)
        assertEquals("1.0.0", e.mgr.runOnce("fillwords", AtomicBoolean(false)).single().version)

        // A tampered release is refused: logged, and the run continues on the installed version.
        e.publish("1.1.0", "2026-12-02T00:00:00Z")
        e.src.setBlob("v1.1.0", "fillwords-1.1.0-android-aarch64", "evil".toByteArray())
        e.logs.clear()
        e.mgr.syncBeforeRun(null)
        assertTrue(e.logs.toString(), e.logs.contains("[sync] before run: all enabled bots"))
        assertTrue(e.logs.toString(), e.logs.any { it.startsWith("[sync] fillwords: FAILED") })
        assertTrue(e.logs.toString(), e.logs.any { it.contains("continuing with the installed version for fillwords") })
        assertEquals("1.0.0", e.mgr.runOnce(null, AtomicBoolean(false)).single().version)

        // A source that throws anything (no network, unexpected error) never escapes.
        val boom = object : ReleaseSource {
            override fun listReleases(repo: String): List<Release> = throw IllegalStateException("no network")
            override fun download(repo: String, asset: ReleaseAsset, out: java.io.OutputStream, maxBytes: Long): Long = throw IllegalStateException("no network")
        }
        val logs = mutableListOf<String>()
        val offline = Manager(File(e.dir, "data"), e.cfg, boom, e.gh, listOf(TOKEN), { _, _ -> Backend(e.device, "su") }, FakeDevice(), log = { logs += it })
        offline.syncBeforeRun(null)
        assertTrue(logs.toString(), logs.any { it.contains("continuing with the installed version") })
        assertEquals("1.0.0", offline.store.installed("fillwords", Channel.STABLE).version)

        // Off: no sync at all.
        val quiet = mutableListOf<String>()
        val off = Manager(File(e.dir, "data"), e.cfg.copy(syncBeforeRun = false), boom, e.gh, listOf(TOKEN), { _, _ -> null }, FakeDevice(), log = { quiet += it })
        off.syncBeforeRun(null)
        assertTrue(quiet.toString(), quiet.isEmpty())
    }

    @Test
    fun syncBeforeRunRespectsQuarantine() {
        val e = Env("mgr-prerun-q", bot(0, "ok"))
        e.publish("1.0.0", "2026-12-01T00:00:00Z")
        e.mgr.sync()
        e.mgr.runOnce(null, AtomicBoolean(false)) // 1.0.0 healthy
        e.publish("1.1.0", "2026-12-02T00:00:00Z")
        e.mgr.sync()
        val broken = Manager(
            File(e.dir, "data"), e.cfg, e.src, e.gh, listOf(TOKEN),
            { _, _ -> Backend(LocalDevice(File(e.dir, "device"), BackendKind.ROOT, bot(4, "stuck")), "su") },
            FakeDevice(),
        )
        broken.runOnce(null, AtomicBoolean(false))
        assertTrue(broken.runOnce(null, AtomicBoolean(false)).single().autoRolledBack)
        e.logs.clear()
        e.mgr.syncBeforeRun(null)
        assertTrue(e.logs.toString(), e.logs.any { it.contains("1.1.0 is quarantined") })
        assertEquals("1.0.0", e.mgr.store.installed("fillwords", Channel.STABLE).version)
    }

    @Test
    fun runIdsAreSortableAndUnique() {
        val ids = (0 until 50).map { Manager.newRunId() }
        assertEquals(ids.toSet().size, ids.size)
        assertEquals(ids.sorted(), ids)
        val d = tempDir("prune")
        for (i in 0 until 35) File(d, "run-%03d".format(i)).mkdirs()
        Manager.pruneRuns(d, 30)
        assertEquals(30, d.listFiles()!!.size)
    }
}
