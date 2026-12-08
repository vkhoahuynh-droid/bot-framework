package com.botframework.manager.core

import java.io.File
import java.io.FileOutputStream

/**
 * After each run: read `report.json`, copy `unknown/` evidence and terminal failure screens to
 * `<data>/collected/unknowns/<bot>/<run_id>/`, and append a [RunRecord] to
 * `<data>/collected/history.jsonl`. `needs_triage` marks runs for the fix loop. Same record
 * format and rules as the Windows manager's `collect` module.
 */
data class RunContext(
    val runId: String,
    val bot: String,
    val version: String,
    val channel: String,
    val device: String,
    val runDir: File,
)

data class RunRecord(
    val runId: String,
    val bot: String,
    val version: String,
    val channel: String,
    val device: String,
    val startedTs: Long,
    val finishedTs: Long,
    val durationMs: Long,
    val exitCode: Int?,
    val outcome: String,
    /** `wall` or `stall` when the manager's watchdog stopped the run. */
    val timeout: String?,
    val levelsDone: Long,
    val events: Map<String, Long>,
    val invalidLines: Long,
    val protocolWarnings: List<String>,
    val reportPresent: Boolean,
    val reportOutcome: String?,
    val errorsTotal: Long,
    /** First fatal error from the report (`code: message`). */
    val fatalError: String?,
    val unknowns: Map<String, Long>,
    val newUnknownReasons: List<String>,
    val collectedFiles: List<String>,
    val runDir: String,
    val collectedDir: String?,
    val needsTriage: Boolean,
    val triageReasons: List<String>,
    val autoRolledBack: Boolean = false,
    val rolledBackFrom: String? = null,
    val rolledBackTo: String? = null,
    /** In-game number of the last completed level (`level_done.label`), when the bot reports it. */
    val lastLevelLabel: String? = null,
) : JsonWritable {
    /** Marks the run for the fix loop after the fact (for example after an auto-rollback). */
    fun withTriageReason(reason: String): RunRecord =
        copy(needsTriage = true, triageReasons = if (reason in triageReasons) triageReasons else triageReasons + reason)

    override fun toJson(): Any? = linkedMapOf(
        "run_id" to runId, "bot" to bot, "version" to version, "channel" to channel, "device" to device,
        "started_ts" to startedTs, "finished_ts" to finishedTs, "duration_ms" to durationMs, "exit_code" to exitCode,
        "outcome" to outcome, "timeout" to timeout, "levels_done" to levelsDone, "events" to events.toSortedMap(),
        "invalid_lines" to invalidLines, "protocol_warnings" to protocolWarnings, "report_present" to reportPresent,
        "report_outcome" to reportOutcome, "errors_total" to errorsTotal, "fatal_error" to fatalError,
        "unknowns" to unknowns.toSortedMap(), "new_unknown_reasons" to newUnknownReasons,
        "collected_files" to collectedFiles, "run_dir" to runDir, "collected_dir" to collectedDir,
        "needs_triage" to needsTriage, "triage_reasons" to triageReasons, "auto_rolled_back" to autoRolledBack,
        "rolled_back_from" to rolledBackFrom, "rolled_back_to" to rolledBackTo,
    ).apply {
        // Optional and Android-only so far; the Windows manager ignores unknown record fields.
        lastLevelLabel?.let { put("last_level_label", it) }
    }

    companion object {
        fun fromJson(m: Map<String, Any?>): RunRecord? {
            fun longMap(k: String): Map<String, Long> =
                (m.obj(k) ?: emptyMap()).mapNotNull { (key, v) -> (v as? Long)?.let { key to it } }.toMap()
            return RunRecord(
                runId = m.str("run_id") ?: return null,
                bot = m.str("bot") ?: return null,
                version = m.str("version") ?: "",
                channel = m.str("channel") ?: "",
                device = m.str("device") ?: "",
                startedTs = m.long("started_ts") ?: 0,
                finishedTs = m.long("finished_ts") ?: 0,
                durationMs = m.long("duration_ms") ?: 0,
                exitCode = m.long("exit_code")?.toInt(),
                outcome = m.str("outcome") ?: "",
                timeout = m.str("timeout"),
                levelsDone = m.long("levels_done") ?: 0,
                events = longMap("events"),
                invalidLines = m.long("invalid_lines") ?: 0,
                protocolWarnings = m.strings("protocol_warnings") ?: emptyList(),
                reportPresent = m.bool("report_present") ?: false,
                reportOutcome = m.str("report_outcome"),
                errorsTotal = m.long("errors_total") ?: 0,
                fatalError = m.str("fatal_error"),
                unknowns = longMap("unknowns"),
                newUnknownReasons = m.strings("new_unknown_reasons") ?: emptyList(),
                collectedFiles = m.strings("collected_files") ?: emptyList(),
                runDir = m.str("run_dir") ?: "",
                collectedDir = m.str("collected_dir"),
                needsTriage = m.bool("needs_triage") ?: false,
                triageReasons = m.strings("triage_reasons") ?: emptyList(),
                autoRolledBack = m.bool("auto_rolled_back") ?: false,
                rolledBackFrom = m.str("rolled_back_from"),
                rolledBackTo = m.str("rolled_back_to"),
                lastLevelLabel = m.str("last_level_label"),
            )
        }
    }
}

/** A run's record before its evidence is copied: the caller may still add triage reasons. */
class Analyzed(val record: RunRecord, internal val files: List<Pair<File, String>>) {
    fun withRecord(r: RunRecord) = Analyzed(r, files)
}

class Collector(dataDir: File) {
    val root = File(dataDir, "collected")
    private val lock = Any()
    val historyPath: File get() = File(root, HISTORY_FILE)

    /** `analyze` then `finish`, with nothing in between. */
    fun collect(ctx: RunContext, result: RunResult): RunRecord = finish(ctx, analyze(ctx, result))

    /** Reads the run's report and evidence list and decides `needs_triage`. Nothing is copied yet. */
    fun analyze(ctx: RunContext, result: RunResult): Analyzed {
        val report: Map<String, Any?>? = try {
            Json.parseObject(File(ctx.runDir, Runner.REPORT_FILE).readText())
        } catch (_: Exception) {
            null
        }
        val unknowns = sortedMapOf<String, Long>()
        report?.obj("unknowns")?.forEach { (k, v) -> unknowns[k] = (v as? Long) ?: 1 }

        // Evidence files: unknown/*.png + index.log, and terminal failure screens.
        val files = mutableListOf<Pair<File, String>>()
        File(ctx.runDir, "unknown").listFiles()?.filter { it.isFile && Util.isSafeFileName(it.name) }?.map { it.name }?.sorted()?.forEach { name ->
            reasonFromFileName(name)?.let { if (it !in unknowns) unknowns[it] = 1 }
            files += File(File(ctx.runDir, "unknown"), name) to "unknown/$name"
        }
        for (screen in FAILURE_SCREENS) {
            val p = File(ctx.runDir, screen)
            if (p.isFile) files += p to screen
        }

        val newReasons = synchronized(lock) { updateKnownReasons(ctx.bot, unknowns.keys) }
        val levelsDone = maxOf(report?.long("levels_done") ?: result.levels, result.levels)
        val fatal = (report?.list("errors") ?: emptyList()).firstNotNullOfOrNull { e ->
            @Suppress("UNCHECKED_CAST")
            (e as? Map<String, Any?>)?.takeIf { it.bool("fatal") == true }?.let { "${it.str("code") ?: "?"}: ${it.str("message") ?: ""}" }
        }
        val timeout = when (result.stop) {
            Stop.WALL_TIMEOUT -> "wall"
            Stop.STALL_TIMEOUT -> "stall"
            else -> null
        }
        val triage = mutableListOf<String>()
        when (result.outcome) {
            "error", "bad_args", "stuck", "spawn_error" -> triage += "outcome ${result.outcome}"
            "unsupported_game" -> triage += "game version not supported by this bot version"
        }
        if (result.stop == Stop.STALL_TIMEOUT) triage += "stalled: no progress events"
        if (result.stop == Stop.WALL_TIMEOUT && levelsDone == 0L) triage += "hit max_run_secs without completing a level"
        if (result.protocolWarnings.isNotEmpty() && result.stop != Stop.SPAWN_FAILED) triage += "protocol violations"
        if (newReasons.isNotEmpty()) triage += "new unknown reasons: ${newReasons.joinToString(", ")}"

        val record = RunRecord(
            runId = ctx.runId, bot = ctx.bot, version = ctx.version, channel = ctx.channel, device = ctx.device,
            startedTs = result.startedMs, finishedTs = result.endedMs,
            durationMs = maxOf(0, result.endedMs - result.startedMs), exitCode = result.exitCode,
            outcome = result.outcome, timeout = timeout, levelsDone = levelsDone, events = result.eventCounts,
            invalidLines = result.invalidLines, protocolWarnings = result.protocolWarnings,
            reportPresent = report != null, reportOutcome = report?.str("outcome"),
            errorsTotal = report?.long("errors_total") ?: 0, fatalError = fatal, unknowns = unknowns,
            newUnknownReasons = newReasons, collectedFiles = emptyList(), runDir = ctx.runDir.path,
            collectedDir = null, needsTriage = triage.isNotEmpty(), triageReasons = triage,
            lastLevelLabel = result.lastLevelLabel,
        )
        return Analyzed(record, files)
    }

    /** Copies the evidence (plus report and logs when triaged) and appends the record to history. */
    fun finish(ctx: RunContext, analyzed: Analyzed): RunRecord {
        var record = analyzed.record
        val files = analyzed.files.toMutableList()
        if (record.needsTriage) {
            for (extra in listOf(Runner.REPORT_FILE, Runner.EVENTS_FILE, Runner.STDERR_FILE)) {
                val p = File(ctx.runDir, extra)
                if (p.isFile) files += p to extra
            }
        }
        if (files.isNotEmpty()) {
            val dest = File(File(File(root, UNKNOWNS_DIR), ctx.bot), ctx.runId)
            val copied = mutableListOf<String>()
            for ((src, rel) in files) {
                val to = File(dest, rel)
                to.parentFile?.mkdirs()
                if (runCatching { src.copyTo(to, overwrite = true) }.isSuccess) copied += rel
            }
            record = record.copy(collectedFiles = copied, collectedDir = dest.path)
            val index = linkedMapOf(
                "run_id" to ctx.runId, "bot" to ctx.bot, "version" to ctx.version, "device" to ctx.device,
                "outcome" to record.outcome, "unknowns" to record.unknowns.toSortedMap(),
                "files" to record.collectedFiles, "triage_reasons" to record.triageReasons,
            )
            Util.writeAtomic(File(dest, "index.json"), Json.pretty(index))
        }
        synchronized(lock) {
            root.mkdirs()
            FileOutputStream(historyPath, true).use { out ->
                out.write((Json.stringify(record) + "\n").toByteArray(Charsets.UTF_8))
                out.fd.sync()
            }
        }
        return record
    }

    /** Records reasons seen for a bot; returns the ones never seen before. */
    private fun updateKnownReasons(bot: String, reasons: Collection<String>): List<String> {
        val path = File(root, KNOWN_REASONS_FILE)
        val known = try {
            Json.parseObject(path.readText()).mapValues { (_, v) -> (v as? List<*>)?.filterIsInstance<String>()?.toSortedSet() ?: sortedSetOf() }.toSortedMap()
        } catch (_: Exception) {
            sortedMapOf<String, java.util.SortedSet<String>>()
        }
        val set = known.getOrPut(bot) { sortedSetOf() }
        val new = reasons.filter { set.add(it) }
        if (new.isNotEmpty()) Util.writeAtomic(path, Json.pretty(known.mapValues { it.value.toList() }))
        return new
    }

    /**
     * Deletes old evidence directories `unknowns/<bot>/<run_id>/`, keeping the newest [keep] per
     * bot among the prunable ones (run ids sort chronologically). A directory is never deleted
     * while its run still waits for the fix loop: `needs_triage` in history and not in
     * `reported.json` `runs`. A directory with no history record yet (evidence copied, record not
     * appended) is kept too. `history.jsonl`, `reported.json` and other files under `collected/`
     * are never touched. Returns the number of directories deleted.
     */
    fun pruneEvidence(keep: Int = KEEP_COLLECTED_EVIDENCE): Int = synchronized(lock) {
        val botDirs = File(root, UNKNOWNS_DIR).listFiles()?.filter { it.isDirectory } ?: return 0
        val records = allRecords()
        val reported = Reported.load(File(root, Triage.REPORTED_FILE))
        // run id -> true when any record for it is still waiting for triage.
        val waiting = HashMap<String, Boolean>()
        for (r in records) {
            val w = r.needsTriage && !reported.runs.containsKey(r.runId)
            waiting[r.runId] = (waiting[r.runId] ?: false) || w
        }
        var deleted = 0
        for (botDir in botDirs) {
            val prunable = botDir.listFiles()
                ?.filter { it.isDirectory && waiting[it.name] == false }
                ?.sortedBy { it.name } ?: continue
            if (prunable.size <= keep) continue
            for (d in prunable.take(prunable.size - keep)) {
                if (d.deleteRecursively()) deleted++
            }
        }
        deleted
    }

    /** Last `limit` records, oldest first. */
    fun history(limit: Int): List<RunRecord> = allRecords().takeLast(limit)

    /** Every record in history.jsonl, oldest first (unreadable lines are skipped). */
    fun allRecords(): List<RunRecord> {
        val text = try {
            historyPath.readText()
        } catch (_: Exception) {
            return emptyList()
        }
        return text.lineSequence().filter { it.isNotBlank() }.mapNotNull { line ->
            runCatching { RunRecord.fromJson(Json.parseObject(line)) }.getOrNull()
        }.toList()
    }

    companion object {
        val FAILURE_SCREENS = listOf("last_stuck.png", "last_error.png", "last_unsolvable.png")
        const val HISTORY_FILE = "history.jsonl"
        const val KNOWN_REASONS_FILE = "known_unknown_reasons.json"
        const val UNKNOWNS_DIR = "unknowns"
        /** Evidence directories kept per bot for runs that no longer wait for triage. */
        const val KEEP_COLLECTED_EVIDENCE = 20

        /** `1765000090000_unknown_screen.png` -> `unknown_screen`. */
        fun reasonFromFileName(name: String): String? {
            val stem = name.removeSuffix(".png").takeIf { name.endsWith(".png") } ?: return null
            val i = stem.indexOf('_')
            if (i < 0) return null
            val ts = stem.substring(0, i)
            val reason = stem.substring(i + 1)
            return if (ts.all { it in '0'..'9' } && reason.isNotEmpty()) reason else null
        }
    }
}
