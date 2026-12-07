package com.botframework.manager.core

import java.io.BufferedWriter
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.OutputStreamWriter
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Runs one bot process: JSON-line events from stdout (saved to `events.jsonl`), stderr to
 * `stderr.log`, and a watchdog for the overall time limit and for stalls (no progress event).
 * Same rules as the Windows manager's `runner` module. The process itself comes from a
 * [ProcessLauncher] (root `su`, Shizuku, or a fake in tests).
 */
interface BotProcess {
    val stdout: InputStream
    val stderr: InputStream

    /** The exit code once the process has ended, else null. */
    fun exitCode(): Int?

    /** Kills the bot and everything it started (screencap, injector...). Best effort, idempotent. */
    fun killTree()
}

fun interface ProcessLauncher {
    /** Starts the bot. Throws when it cannot be started (counted as `spawn_error`). */
    fun start(spec: RunSpec): BotProcess
}

data class RunSpec(
    /** Executable path as the privileged shell sees it. */
    val program: String,
    val args: List<String>,
    /** Local (app-private) folder for events.jsonl, stderr.log and the pulled artifacts. */
    val runDir: File,
    val maxRunMs: Long,
    val stallTimeoutMs: Long,
)

enum class Stop { EXITED, WALL_TIMEOUT, STALL_TIMEOUT, CANCELLED, SPAWN_FAILED }

data class RunResult(
    val stop: Stop,
    val exitCode: Int?,
    /** Contract exit name (`ok`, `stuck`...), or `timeout`, `cancelled`, `spawn_error`. */
    val outcome: String,
    val startedMs: Long,
    val endedMs: Long,
    val eventCounts: Map<String, Long>,
    /** stdout lines that were not contract events. */
    val invalidLines: Long,
    /** Highest `level_done.level` seen. */
    val levels: Long,
    val started: Map<String, Any?>?,
    val finished: Map<String, Any?>?,
    val protocolWarnings: List<String>,
    /** `label` of the last `level_done` that had one: the in-game number of the level just completed. */
    val lastLevelLabel: String? = null,
)

object Runner {
    /** Events that show the bot is moving. `stuck` and `error` are not progress. */
    val PROGRESS_EVENTS = setOf("started", "level_done", "ad_closed", "unknown_recorded")
    const val EVENTS_FILE = "events.jsonl"
    const val STDERR_FILE = "stderr.log"
    const val REPORT_FILE = "report.json"
    /** After the process exits (or is killed), how long to wait for its pipes to close. */
    private const val DRAIN_GRACE_MS = 3_000L
    private const val TICK_MS = 100L
    /** Bot-provided text: kept short for the UI and the record. */
    private const val MAX_LABEL = 64

    /** Contract exit name; unknown non-zero codes (panics: 101) count as `error`. */
    fun exitName(code: Int): String = when (code) {
        0 -> "ok"
        2 -> "bad_args"
        3 -> "device"
        4 -> "stuck"
        5 -> "unsupported_game"
        6 -> "root_required"
        else -> "error"
    }

    private sealed class Msg {
        class Line(val text: String) : Msg()
        object Eof : Msg()
    }

    /**
     * Runs the bot to completion or until the watchdog or `cancel` stops it. `onLine` sees every
     * stdout line with its parsed event (null when it is not an event), for live display.
     */
    fun run(
        spec: RunSpec,
        launcher: ProcessLauncher,
        cancel: AtomicBoolean,
        clock: () -> Long = { System.nanoTime() / 1_000_000 },
        onLine: (String, Map<String, Any?>?) -> Unit = { _, _ -> },
    ): RunResult {
        val startedMs = Util.nowMs()
        val counts = sortedMapOf<String, Long>()
        val warnings = mutableListOf<String>()
        fun spawnFailed(msg: String) = RunResult(
            Stop.SPAWN_FAILED, null, "spawn_error", startedMs, Util.nowMs(), counts, 0, 0, null, null, listOf(msg),
        )
        if (!spec.runDir.isDirectory && !spec.runDir.mkdirs()) return spawnFailed("cannot create ${spec.runDir}")
        val events: BufferedWriter
        val stderrOut: FileOutputStream
        try {
            events = BufferedWriter(OutputStreamWriter(FileOutputStream(File(spec.runDir, EVENTS_FILE)), Charsets.UTF_8))
            stderrOut = FileOutputStream(File(spec.runDir, STDERR_FILE))
        } catch (e: Exception) {
            return spawnFailed("cannot create run logs: ${e.text}")
        }
        val proc = try {
            launcher.start(spec)
        } catch (e: Exception) {
            runCatching { events.close() }
            runCatching { stderrOut.close() }
            return spawnFailed("cannot start ${spec.program}: ${e.text}")
        }

        // stderr goes straight to the log file; the manager never parses it.
        val stderrDone = Thread {
            try {
                proc.stderr.use { input -> stderrOut.use { out -> input.copyTo(out) } }
            } catch (_: Exception) {
            }
        }.apply { isDaemon = true; name = "bot-stderr"; start() }
        val queue = LinkedBlockingQueue<Msg>()
        Thread {
            try {
                proc.stdout.bufferedReader(Charsets.UTF_8).use { r ->
                    while (true) queue.put(Msg.Line(r.readLine() ?: break))
                }
            } catch (_: Exception) {
            }
            queue.put(Msg.Eof)
        }.apply { isDaemon = true; name = "bot-stdout"; start() }

        val start = clock()
        var lastProgress = start
        var exitedAt: Long? = null
        var eof = false
        var stop: Stop? = null
        var exitCode: Int? = null
        var firstEvent: String? = null
        var levels = 0L
        var lastLabel: String? = null
        var invalid = 0L
        var started: Map<String, Any?>? = null
        var finished: Map<String, Any?>? = null

        while (true) {
            when (val msg = queue.poll(TICK_MS, TimeUnit.MILLISECONDS)) {
                is Msg.Line -> {
                    val line = msg.text.trimEnd('\r', '\n')
                    runCatching { events.write(line); events.newLine(); events.flush() }
                    val ev = parseEvent(line)
                    if (ev != null) {
                        val name = ev.str("event")!!
                        if (firstEvent == null) firstEvent = name
                        counts[name] = (counts[name] ?: 0) + 1
                        if (name in PROGRESS_EVENTS) lastProgress = clock()
                        when (name) {
                            "started" -> started = ev
                            "finished" -> finished = ev
                            "level_done" -> {
                                levels = maxOf(levels, ev.long("level") ?: 0)
                                ev.str("label")?.takeIf { it.isNotBlank() }?.let { lastLabel = it.take(MAX_LABEL) }
                            }
                        }
                    } else if (line.isNotBlank()) {
                        invalid++
                    }
                    runCatching { onLine(line, ev) }
                }
                is Msg.Eof -> eof = true
                null -> {}
            }
            if (exitedAt == null) {
                proc.exitCode()?.let { exitCode = it; exitedAt = clock() }
            }
            if (exitedAt == null && stop == null) {
                val now = clock()
                val reason = when {
                    cancel.get() -> Stop.CANCELLED
                    now - start >= spec.maxRunMs -> Stop.WALL_TIMEOUT
                    now - lastProgress >= spec.stallTimeoutMs -> Stop.STALL_TIMEOUT
                    else -> null
                }
                if (reason != null) {
                    proc.killTree()
                    val deadline = clock() + DRAIN_GRACE_MS
                    while (proc.exitCode() == null && clock() < deadline) Thread.sleep(20)
                    exitCode = proc.exitCode()
                    exitedAt = clock()
                    stop = reason
                }
            }
            val t = exitedAt
            if (t != null && (eof || clock() - t >= DRAIN_GRACE_MS)) break
        }
        runCatching { events.close() }
        stderrDone.join(DRAIN_GRACE_MS)

        val finalStop = stop ?: Stop.EXITED
        val outcome = when (finalStop) {
            Stop.EXITED -> exitCode?.let(::exitName) ?: "error"
            Stop.WALL_TIMEOUT, Stop.STALL_TIMEOUT -> "timeout"
            Stop.CANCELLED -> "cancelled"
            Stop.SPAWN_FAILED -> "spawn_error"
        }
        if (finalStop == Stop.EXITED) {
            checkProtocol(firstEvent, finished, exitCode, counts["finished"] ?: 0, invalid, warnings)
        }
        return RunResult(finalStop, exitCode, outcome, startedMs, Util.nowMs(), counts, invalid, levels, started, finished, warnings, lastLabel)
    }

    /** A contract event: a JSON object with a string `event`. */
    fun parseEvent(line: String): Map<String, Any?>? {
        val t = line.trim()
        if (!t.startsWith("{")) return null
        return try {
            Json.parseObject(t).takeIf { it["event"] is String }
        } catch (_: Json.ParseException) {
            null
        }
    }

    /** Contract ordering rules for a run that ended on its own. */
    fun checkProtocol(
        firstEvent: String?,
        finished: Map<String, Any?>?,
        exitCode: Int?,
        finishedCount: Long,
        invalidLines: Long,
        out: MutableList<String>,
    ) {
        when (firstEvent) {
            null -> out += "no events on stdout"
            "started", "error" -> {}
            else -> out += "first event is $firstEvent, expected started or error"
        }
        if (finished == null) {
            out += "no finished event"
        } else {
            val code = finished.long("exit_code")
            if (code != exitCode?.toLong()) {
                out += "finished.exit_code ${code ?: "None"} differs from the process exit code ${exitCode ?: "None"}"
            }
        }
        if (finishedCount > 1) out += "more than one finished event"
        if (invalidLines > 0) out += "$invalidLines stdout lines were not JSON events"
    }
}
