package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class EvidencePruneTest {
    private val keep = Collector.KEEP_COLLECTED_EVIDENCE

    private fun rec(bot: String, runId: String, needsTriage: Boolean) = RunRecord(
        runId, bot, "1.0.0", "stable", "Phone", 1, 2, 1, if (needsTriage) 4 else 0, if (needsTriage) "stuck" else "ok", null, 1,
        emptyMap(), 0, emptyList(), true, null, 0, null, emptyMap(), emptyList(), emptyList(), "", null,
        needsTriage, if (needsTriage) listOf("outcome stuck") else emptyList(),
    )

    private class Env(dir: File) {
        val collector = Collector(dir)
        val reported = Reported()

        fun add(r: RunRecord, reportedRun: Boolean = false) {
            val d = File(collector.root, "unknowns/${r.bot}/${r.runId}")
            File(d, "unknown").mkdirs()
            File(d, "unknown/1_unknown_screen.png").writeText("png")
            File(d, "index.json").writeText("{}")
            collector.root.mkdirs()
            collector.historyPath.appendText(Json.stringify(r.copy(collectedDir = d.path)) + "\n")
            if (reportedRun) reported.runs[r.runId] = ReportedRun("fp", "issue_opened", 1, 1)
        }

        fun saveReported() = Util.writeAtomic(File(collector.root, Triage.REPORTED_FILE), Json.pretty(reported))
        fun dirs(bot: String) = File(collector.root, "unknowns/$bot").listFiles()?.filter { it.isDirectory }?.map { it.name }?.sorted() ?: emptyList()
    }

    private fun id(i: Int) = "20261208-1200%02d-000-%06d".format(i % 60, i)

    @Test
    fun reportedEvidenceKeepsOnlyTheNewestPerBot() {
        val e = Env(tempDir("prune-reported"))
        val ids = (0 until 25).map { id(it) }
        ids.forEach { e.add(rec("fillwords", it, needsTriage = true), reportedRun = true) }
        e.saveReported()
        val history = e.collector.historyPath.readText()
        val reportedText = File(e.collector.root, Triage.REPORTED_FILE).readText()

        assertEquals(5, e.collector.pruneEvidence())
        assertEquals(ids.takeLast(keep), e.dirs("fillwords"))
        // Metadata files are untouched.
        assertEquals(history, e.collector.historyPath.readText())
        assertEquals(reportedText, File(e.collector.root, Triage.REPORTED_FILE).readText())
        // Idempotent.
        assertEquals(0, e.collector.pruneEvidence())
    }

    @Test
    fun unreportedTriageEvidenceIsNeverDeleted() {
        val e = Env(tempDir("prune-unreported"))
        val pending = (0 until 30).map { id(it) }
        pending.forEach { e.add(rec("fillwords", it, needsTriage = true)) }
        e.saveReported()
        assertEquals(0, e.collector.pruneEvidence())
        assertEquals(pending, e.dirs("fillwords"))

        // Newer clean runs are pruned to the limit; the older pending ones still all stay.
        val clean = (30 until 55).map { id(it) }
        clean.forEach { e.add(rec("fillwords", it, needsTriage = false)) }
        assertEquals(5, e.collector.pruneEvidence())
        assertEquals((pending + clean.takeLast(keep)).sorted(), e.dirs("fillwords"))
    }

    @Test
    fun missingOrCorruptReportedFileProtectsTriageRuns() {
        val e = Env(tempDir("prune-corrupt"))
        (0 until 25).forEach { e.add(rec("fillwords", id(it), needsTriage = true), reportedRun = true) }
        File(e.collector.root, Triage.REPORTED_FILE).writeText("{not json")
        assertEquals(0, e.collector.pruneEvidence())
        assertEquals(25, e.dirs("fillwords").size)
    }

    @Test
    fun dirsWithoutAHistoryRecordAreKept() {
        val e = Env(tempDir("prune-orphan"))
        (0 until 25).forEach { e.add(rec("fillwords", id(it), needsTriage = false)) }
        // Evidence copied before its record is appended (in flight) is older than the rest.
        File(e.collector.root, "unknowns/fillwords/00000000-inflight").mkdirs()
        assertEquals(5, e.collector.pruneEvidence())
        assertTrue("00000000-inflight" in e.dirs("fillwords"))
        assertEquals(keep + 1, e.dirs("fillwords").size)
    }

    @Test
    fun botsArePrunedIndependently() {
        val e = Env(tempDir("prune-bots"))
        val a = (0 until 23).map { id(it) }
        val b = (100 until 110).map { id(it) }
        a.forEach { e.add(rec("alpha", it, needsTriage = false)) }
        b.forEach { e.add(rec("beta", it, needsTriage = true), reportedRun = true) }
        e.saveReported()
        File(e.collector.root, Collector.KNOWN_REASONS_FILE).writeText("{}")
        assertEquals(3, e.collector.pruneEvidence())
        assertEquals(a.takeLast(keep), e.dirs("alpha"))
        assertEquals(b, e.dirs("beta"))
        assertTrue(File(e.collector.root, Collector.KNOWN_REASONS_FILE).isFile)
        assertTrue(e.collector.historyPath.isFile)
    }

    @Test
    fun reportPendingPrunesReportedRunsButNotADryRun() {
        val dir = tempDir("prune-triage")
        val cfg = ManagerConfig(bots = listOf(botConfig(channel = Channel.BETA)), fixLoop = FixLoopConfig(enabled = true, diagnosticsRepo = "o/bot-diagnostics"))
        val collector = Collector(dir)
        val triage = Triage(cfg, collector, FakeGitHub(), listOf(TOKEN))
        val env = Env(dir)
        // 25 runs of one failure: one issue, the rest counted as duplicates.
        val ids = (0 until 25).map { id(it) }
        ids.forEach { env.add(rec("fillwords", it, needsTriage = true)) }

        triage.reportPending(true)
        assertEquals(25, env.dirs("fillwords").size)
        assertFalse(triage.reportedPath.exists())

        val out = triage.reportPending(false)
        assertEquals(25, out.size)
        assertEquals(ids.takeLast(keep), env.dirs("fillwords"))
        assertEquals(0, triage.pendingCount())
    }
}
