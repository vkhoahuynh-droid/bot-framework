package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class TriageTest {
    private fun rec(runId: String, reasons: List<String> = listOf("outcome stuck"), fatal: String? = "stuck: no progress", version: String = "0.2.0-beta.1", device: String = "Phone A") = RunRecord(
        runId, "fillwords", version, "beta", device, 1, 2, 1, 4, "stuck", null, 2, mapOf("level_done" to 2L), 0, emptyList(), true, "stuck", 1,
        fatal, mapOf("unknown_screen" to 1L), emptyList(), emptyList(), "", null, true, reasons,
    )

    @Test
    fun fingerprintMatchesTheWindowsManagerFormula() {
        // Vectors computed independently: sha256(json.dumps([...], separators=(',',':')))[:16].
        val a = rec("r1", listOf("protocol violations", "outcome stuck"), "stuck: no progress")
        assertEquals("96df7cf8d9a5b3fd", Triage.fingerprint(a))
        val b = rec("r2", listOf("new unknown reasons: unknown_screen"), null, version = "1.0.0")
        assertEquals("b9e3e5b414f74d28", Triage.fingerprint(b))
        // Device, run id, message and the auto-rollback reason do not change it.
        assertEquals(Triage.fingerprint(a), Triage.fingerprint(a.copy(runId = "zz", device = "Other", fatalError = "stuck: different text")
            .withTriageReason("auto-rolled back 0.2.0-beta.1 -> 0.1.0")))
        assertFalse(Triage.fingerprint(a) == Triage.fingerprint(a.copy(version = "0.2.0-beta.2")))
    }

    @Test
    fun mdSafeNeutralizesMarkdownAndSecrets() {
        val s = Triage.mdSafe("hi @team `code` <b>x</b>\nnext $TOKEN", listOf(TOKEN), 200)
        assertFalse(s.contains("`") || s.contains("<") || s.contains("\n") || s.contains(TOKEN))
        assertTrue(s.contains("@​team"))
        assertEquals("abc…", Triage.mdSafe("abcdef", emptyList(), 3))
        val fenced = Triage.fencedJson(linkedMapOf("x" to "```@<"))
        assertFalse(fenced.contains("`") || fenced.contains("@") || fenced.contains("<"))
        assertEquals("```@<", Json.parseObject(fenced)["x"])
    }

    private class Env(
        val dir: File,
        val gh: FakeGitHub = FakeGitHub(),
        diag: String? = "o/bot-diagnostics",
        window: Long = 86_400,
        val diagGh: FakeGitHub? = null,
        secrets: List<String> = listOf(TOKEN),
    ) {
        val cfg = ManagerConfig(bots = listOf(botConfig(channel = Channel.BETA)), fixLoop = FixLoopConfig(enabled = true, diagnosticsRepo = diag, dedupWindowSecs = window))
        val collector = Collector(dir)
        val triage = Triage(cfg, collector, gh, secrets, bundleGh = diagGh)

        fun add(r: RunRecord) {
            val d = File(collector.root, "unknowns/fillwords/${r.runId}")
            File(d, "unknown").mkdirs()
            File(d, "stderr.log").writeText("[bot] token $TOKEN\n[gh] diag $DIAG_TOKEN\n")
            File(d, "unknown/1_unknown_screen.png").writeText("png")
            collector.root.mkdirs()
            collector.historyPath.appendText(Json.stringify(r.copy(collectedDir = d.path)) + "\n")
        }
    }

    @Test
    fun newFailureOpensOneIssueWithBundleAndMetadata() {
        val e = Env(tempDir("triage-open"))
        e.add(rec("r1"))
        val out = e.triage.reportPending(false)
        val action = out.single().action as TriageAction.Opened
        assertEquals(1L, action.issue)
        assertEquals(listOf("o/fillwords" to "bot-failure"), e.gh.labels)
        val (bundleRepo, name, bytes) = e.gh.uploads.single()
        assertEquals("o/bot-diagnostics" to "fillwords-r1.zip", bundleRepo to name)
        assertFalse("bundle leaks the token", String(bytes, Charsets.ISO_8859_1).contains(TOKEN))
        assertEquals("diagnostics", e.gh.drafts.single().tagName)
        val (repo, issue, title) = e.gh.issues.single()
        assertEquals("o/fillwords", repo)
        assertTrue(title, title.startsWith("[bot-failure] fillwords 0.2.0-beta.1: outcome stuck ("))
        val body = issue.body!!
        val fp = out.single().fingerprint
        assertTrue(body.startsWith("<!-- bot-failure-fingerprint: $fp -->"))
        assertTrue(body.contains("The Android bot manager flagged run `r1`"))
        val meta = Json.parseObject(body.substringAfter("### Metadata\n\n```json\n").substringBefore("\n```"))
        assertEquals(1L, meta["schema"])
        assertEquals(fp, meta["fingerprint"])
        assertEquals("fillwords-r1.zip", meta["bundle_asset_name"])
        assertEquals(Util.sha256Hex(bytes), meta["bundle_sha256"])
        assertEquals(bytes.size.toLong(), meta["bundle_size"])
        assertEquals(MANAGER_VERSION, meta["manager_version"])
        assertEquals(listOf("unknown_screen"), meta["unknown_reasons"])
        for (k in listOf("bot", "version", "channel", "device", "run_id", "outcome", "exit_code", "timeout", "levels_done", "triage_reasons",
            "new_unknown_reasons", "fatal_error", "auto_rolled_back", "rolled_back_from", "rolled_back_to", "bundle_repo", "bundle_tag",
            "bundle_release_id", "bundle_asset_id")) assertTrue(k, meta.containsKey(k))
        assertFalse(body.contains(TOKEN))
        // reported.json makes the next pass a no-op.
        assertTrue(e.triage.reportPending(false).isEmpty())
        assertEquals(0, e.triage.pendingCount())
        assertEquals(mapOf("r1" to "https://github.com/o/fillwords/issues/1"), e.triage.issueLinks())
    }

    @Test
    fun dedupCountsWithinTheWindowAndAnnouncesRollbacks() {
        val e = Env(tempDir("triage-dedup"))
        e.add(rec("r1", device = "A"))
        e.triage.reportPending(false)
        e.add(rec("r2", device = "B"))
        e.add(rec("r3", device = "C").copy(autoRolledBack = true, rolledBackFrom = "0.2.0-beta.1", rolledBackTo = "0.1.0").withTriageReason("auto-rolled back 0.2.0-beta.1 -> 0.1.0"))
        val out = e.triage.reportPending(false)
        assertEquals(TriageAction.Counted(1), out[0].action)
        assertEquals(TriageAction.Commented(1), out[1].action)
        assertEquals(1, e.gh.issues.size)
        assertTrue(e.gh.comments.single().third.contains("Auto-rollback"))
        val reported = Reported.load(e.triage.reportedPath)
        assertEquals(3L, reported.fingerprints.values.single().occurrences)
    }

    @Test
    fun afterTheWindowAnOpenIssueGetsACommentAndAClosedOneIsReopenedAsNew() {
        var now = 1_000_000L
        val e = Env(tempDir("triage-window"), window = 60)
        e.add(rec("r1"))
        e.triage.reportPending(false) { now }
        now += 61_000
        e.add(rec("r2"))
        assertEquals(TriageAction.Commented(1), e.triage.reportPending(false) { now }.single().action)
        assertEquals(0, e.gh.uploads.size - 1) // no new bundle for an occurrence
        now += 61_000
        e.gh.closed += 1
        e.add(rec("r3"))
        assertEquals(TriageAction.Opened(2, "https://github.com/o/fillwords/issues/2"), e.triage.reportPending(false) { now }.single().action)
        assertEquals(2, e.gh.uploads.size)
    }

    @Test
    fun failedReportsAreRetriedAndPassesAreCapped() {
        val e = Env(tempDir("triage-retry"))
        e.gh.failUploads = true
        e.add(rec("r1"))
        assertTrue(e.triage.reportPending(false).single().action is TriageAction.Failed)
        assertEquals(1, e.triage.pendingCount())
        e.gh.failUploads = false
        assertTrue(e.triage.reportPending(false).single().action is TriageAction.Opened)

        val many = Env(tempDir("triage-cap"))
        for (i in 0 until 12) many.add(rec("m$i", listOf("outcome stuck", "variant $i")))
        val out = many.triage.reportPending(false)
        assertEquals(Triage.MAX_NEW_ISSUES_PER_PASS, out.count { it.action is TriageAction.Opened })
        assertEquals(2, out.count { (it.action as? TriageAction.Failed)?.error?.contains("deferred") == true })
    }

    @Test
    fun dryRunSendsAndWritesNothingAndNoTokenIsRefused() {
        val e = Env(tempDir("triage-dry"))
        e.add(rec("r1"))
        e.add(rec("r2"))
        val out = e.triage.reportPending(true)
        assertTrue(out[0].action is TriageAction.DryRun && (out[0].action as TriageAction.DryRun).detail.contains("fillwords-r1.zip"))
        assertTrue((out[1].action as TriageAction.DryRun).detail.contains("duplicate"))
        assertTrue(e.gh.issues.isEmpty() && e.gh.uploads.isEmpty())
        assertFalse(e.triage.reportedPath.exists())

        val noToken = Env(tempDir("triage-notoken"), gh = FakeGitHub(token = false))
        noToken.add(rec("r1"))
        try {
            noToken.triage.reportPending(false); org.junit.Assert.fail()
        } catch (ex: ManagerException) {
            assertTrue(ex.text.contains("token"))
        }
    }

    @Test
    fun separateDiagnosticsTokenHandlesOnlyBundleCalls() {
        val diag = FakeGitHub()
        val e = Env(tempDir("triage-diag-token"), diagGh = diag, secrets = listOf(TOKEN, DIAG_TOKEN))
        e.add(rec("r1").copy(fatalError = "stuck: saw $DIAG_TOKEN"))
        assertTrue(e.triage.reportPending(false).single().action is TriageAction.Opened)
        // Draft release and upload went to the diagnostics client only.
        val (bundleRepo, name, bytes) = diag.uploads.single()
        assertEquals("o/bot-diagnostics" to "fillwords-r1.zip", bundleRepo to name)
        assertEquals("diagnostics", diag.drafts.single().tagName)
        assertTrue(e.gh.uploads.isEmpty() && e.gh.drafts.isEmpty())
        // Labels and the issue stayed on the main client.
        assertEquals(1, e.gh.issues.size)
        assertTrue(diag.issues.isEmpty() && diag.labels.isEmpty())
        // Neither token leaks into the bundle or the issue.
        val text = String(bytes, Charsets.ISO_8859_1)
        assertFalse("bundle leaks the main token", text.contains(TOKEN))
        assertFalse("bundle leaks the diagnostics token", text.contains(DIAG_TOKEN))
        val (_, issue, title) = e.gh.issues.single()
        assertFalse(issue.body!!.contains(DIAG_TOKEN) || title.contains(DIAG_TOKEN))
        assertTrue(issue.body!!.contains("REDACTED"))
    }

    @Test
    fun withoutDiagnosticsTokenBundlesUseTheMainClient() {
        val e = Env(tempDir("triage-diag-fallback"))
        e.add(rec("r1"))
        assertTrue(e.triage.reportPending(false).single().action is TriageAction.Opened)
        assertEquals("o/bot-diagnostics", e.gh.uploads.single().first)
        assertEquals(1, e.gh.drafts.size)
        assertEquals(1, e.gh.issues.size)
    }

    @Test
    fun scrubberRedactsTheDiagnosticsToken() {
        val s = Triage.mdSafe("auth $DIAG_TOKEN", listOf(TOKEN, DIAG_TOKEN), 200)
        assertFalse(s.contains(DIAG_TOKEN))
        val raw = "x${DIAG_TOKEN}y".toByteArray()
        assertFalse(String(Bundles.scrub(raw, listOf(DIAG_TOKEN), false), Charsets.ISO_8859_1).contains(DIAG_TOKEN))
        // Binary files lose only listed secrets, so the diagnostics token must be in the list.
        assertTrue(String(Bundles.scrub(raw, listOf(TOKEN), false), Charsets.ISO_8859_1).contains(DIAG_TOKEN))
    }

    private companion object {
        const val DIAG_TOKEN = "github_pat_DIAGdiagDIAGdiagDIAGdiag0123"
    }
}
