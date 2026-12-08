package com.botframework.manager.core

import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/** Compared with bot.json `minManagerVersion`; keep in step with `versionName` in app/build.gradle.kts. */
const val MANAGER_VERSION = "0.1.0"

/** What the manager needs to know about this phone. */
interface DeviceInfo {
    /** Installed `versionCode` of a package, or null when it is not installed. */
    fun versionCode(packageName: String): Long?
    /** `Build.SUPPORTED_ABIS`. */
    val abis: List<String>
    /** Name used in run records and issues (for example `Pixel 7`). */
    val deviceName: String
}

/** The privileged backend for this pass (null: neither root nor Shizuku is usable). */
fun interface BackendProvider {
    fun resolve(preference: BackendPreference, suPath: String?): Backend?
}

/** A resolved backend: device file/process access plus the su binary that works (root only). */
class Backend(val files: DeviceFiles, val su: String?)

/** Bots built into the APK (`libbot_<name>.so` + `assets/bundled/<name>/`), verified against their bot.json. */
fun interface BundledProvider {
    fun bundled(name: String): Installed?
}

sealed class Prepared {
    data class Run(
        val runId: String,
        val bot: String,
        val channel: Channel,
        val version: String,
        val installed: Installed,
        val shell: ShellChoice,
        val allowUntested: Boolean,
    ) : Prepared()

    data class Skip(val bot: String, val reason: String) : Prepared()
}

/** One line of a bot's stdout, for the live log. */
data class LiveLine(val bot: String, val runId: String, val line: String, val event: Map<String, Any?>?)

class Manager(
    private val dataDir: File,
    private val config: ManagerConfig,
    private val source: ReleaseSource?,
    private val github: GitHubWrite?,
    private val secrets: List<String>,
    private val backends: BackendProvider,
    private val device: DeviceInfo,
    private val bundled: BundledProvider = BundledProvider { null },
    private val log: (String) -> Unit = {},
    /** Lists the token's repositories for [discoverBots] (the GitHub client; null in setups without one). */
    private val repos: RepoLister? = null,
    /**
     * Client with the optional separate diagnostics token, used only for bundle uploads to the
     * diagnostics repo; null falls back to [github]. Its token must also be in [secrets].
     */
    private val diagnosticsGithub: GitHubWrite? = null,
) {
    val store = Store(dataDir, MANAGER_VERSION, config.healthCheck)
    val collector = Collector(dataDir)
    val triage = Triage(config, collector, github, secrets, bundleGh = diagnosticsGithub, managerVersion = MANAGER_VERSION) { log("[triage] $it") }

    /** Installs the newest release of each enabled `release` bot. Returns (bot, message, ok). */
    fun sync(only: String? = null): List<Triple<String, String, Boolean>> {
        val src = source ?: return listOf(Triple("-", "no release source configured", false))
        return config.bots.filter { it.enabled && it.source == "release" && (only == null || it.name == only) }.map { bot ->
            try {
                val msg = when (val o = store.sync(bot, bot.channel, src)) {
                    SyncOutcome.NoRelease -> "no ${bot.channel.id} release with a bot.json yet"
                    is SyncOutcome.UpToDate -> "${o.version} is current"
                    is SyncOutcome.Installed -> "installed ${o.version}" + (o.previous?.let { " (previous $it)" } ?: "") +
                        if (config.healthCheck.enabled) ", health pending" else ""
                    is SyncOutcome.Quarantined -> "${o.version} is quarantined after an auto-rollback; not installed (unquarantine to allow)"
                }
                log("[sync] ${bot.name} (${bot.channel.id}): $msg")
                Triple(bot.name, msg, true)
            } catch (e: ManagerException) {
                log("[sync] ${bot.name}: FAILED: ${e.text}")
                Triple(bot.name, e.text, false)
            }
        }
    }

    /**
     * Best-effort sync before a manual run of `only` (or every enabled bot). Never throws: no
     * network, a GitHub error or a tampered release is logged and the run uses the installed
     * version. Quarantined versions stay skipped (see [Store.sync]). No-op when `sync_before_run` is off.
     */
    fun syncBeforeRun(only: String?) {
        if (!config.syncBeforeRun) return
        log("[sync] before run: ${only ?: "all enabled bots"}")
        try {
            val failed = sync(only).filter { !it.third }
            if (failed.isNotEmpty()) log("[sync] before run: continuing with the installed version for ${failed.joinToString { it.first }}")
        } catch (e: Exception) {
            log("[sync] before run FAILED: ${e.text}; continuing with the installed version")
        }
    }

    /**
     * Finds bots in the repositories the token can read and merges new ones into a copy of the
     * config (existing bots keep all their settings). The caller saves [DiscoveryResult.config].
     */
    fun discoverBots(): DiscoveryResult {
        val lister = repos ?: fail("bot discovery needs a GitHub token (Settings)")
        val src = source ?: fail("no release source configured")
        return Discovery.discover(config, lister, src, MANAGER_VERSION, log).also { log("[discover] ${it.summary()}") }
    }

    fun installedFor(bot: BotConfig): Installed =
        if (bot.source == "bundled") bundled.bundled(bot.name) ?: fail("${bot.name}: no bundled build in this APK")
        else store.installed(bot.name, bot.channel)

    /** Checks the gates and picks the shell for each bot. */
    fun prepare(backend: Backend?, only: String? = null): List<Prepared> =
        config.bots.filter { it.enabled && (only == null || it.name == only) }.map { bot ->
            val installed = try {
                installedFor(bot)
            } catch (e: ManagerException) {
                return@map Prepared.Skip(bot.name, e.text)
            }
            val m = installed.manifest
            when (val g = Gates.check(m, backend?.files?.backend, backend?.su, device.versionCode(m.packageName), config.allowUntestedVersion, device.abis)) {
                is Gate.Skip -> Prepared.Skip(bot.name, g.reason)
                is Gate.Run -> Prepared.Run(newRunId(), bot.name, bot.channel, installed.version, installed, g.shell, g.allowUntested)
            }
        }

    /** Copies the executable and assets to `/data/local/tmp/bot-manager/...` (skipping files whose hash already matches). */
    fun stage(files: DeviceFiles, bot: String, inst: Installed, shell: ShellChoice): StagedBot {
        val dir = RemoteLayout.versionDir(bot, inst.version)
        files.mkdirs(dir)
        fun put(local: File, name: String, sha: String, exec: Boolean): String {
            val remote = "$dir/$name"
            if (files.sha256(remote) != sha) {
                local.inputStream().use { files.writeFile(remote, it, exec) }
                val got = files.sha256(remote)
                if (got != sha) fail("staged $name has SHA-256 ${got ?: "none"}, expected $sha")
            }
            return remote
        }
        val p = inst.manifest.local ?: fail("no android-local build")
        // A bundled executable is already exec-able in nativeLibraryDir for root; the shell uid
        // (Shizuku) gets a verified copy in /data/local/tmp like a downloaded one.
        val exe = if (inst.source == "bundled" && files.backend == BackendKind.ROOT) inst.exe.path
        else put(inst.exe, p.file, p.sha256, exec = true)
        val byFile = inst.manifest.localFiles().filter { it.arg != null }.associateBy { it.file }
        val assets = inst.assets.map { (flag, local) ->
            val ref = byFile[local.name] ?: fail("asset ${local.name} is not in the manifest")
            flag to put(local, ref.file, ref.sha256, exec = false)
        }
        if (shell is ShellChoice.Shizuku) {
            val shim = RemoteLayout.RISH_SHIM_BODY.toByteArray()
            files.mkdirs(RemoteLayout.RISH_SHIM.substringBeforeLast('/'))
            if (files.sha256(RemoteLayout.RISH_SHIM) != Util.sha256Hex(shim)) {
                files.writeFile(RemoteLayout.RISH_SHIM, shim.inputStream(), executable = true)
            }
        }
        files.fixOwnership()
        return StagedBot(exe, assets)
    }

    /** Runs a prepared bot under the watchdog and collects its evidence. */
    fun execute(run: Prepared.Run, backend: Backend, cancel: AtomicBoolean, onLine: (LiveLine) -> Unit = {}): RunRecord {
        val bot = config.bot(run.bot) ?: fail("${run.bot} is not configured")
        val files = backend.files
        val localRun = File(File(File(File(dataDir, "runs"), Util.safeComponent(run.bot)), "local"), run.runId)
        val remoteRun = RemoteLayout.runDir(run.bot, run.runId)
        log("[run] ${run.bot} ${run.version} via ${files.label} (${run.runId}, shell ${run.shell})")
        val result: RunResult = try {
            val staged = stage(files, run.bot, run.installed, run.shell)
            val persistent = bot.persistentDataDir?.let { flag ->
                RemoteLayout.persistentDir(run.bot).also(files::mkdirs).let { flag to it }
            }
            files.mkdirs(remoteRun)
            val args = BotArgs.build(
                run.shell, bot.inputMode, remoteRun, config.maxLevelsFor(bot), run.allowUntested, staged.assets, persistent, bot.extraArgs,
                targetLevel = bot.targetLevel,
            )
            val spec = RunSpec(staged.exe, args, localRun, config.maxRunSecsFor(bot) * 1000, config.stallTimeoutSecsFor(bot) * 1000)
            Runner.run(spec, { files.start(LaunchSpec(remoteRun, it.program, it.args)) }, cancel) { line, ev ->
                onLine(LiveLine(run.bot, run.runId, line, ev))
            }
        } catch (e: Exception) {
            // Staging or launch preparation failed: the bot never started.
            localRun.mkdirs()
            val now = Util.nowMs()
            RunResult(Stop.SPAWN_FAILED, null, "spawn_error", now, now, emptyMap(), 0, 0, null, null, listOf(e.text))
        }
        pullArtifacts(files, remoteRun, localRun)
        runCatching { files.removeTree(remoteRun) }

        val ctx = RunContext(run.runId, run.bot, run.version, run.channel.id, device.deviceName, localRun)
        val analyzed = collector.analyze(ctx, result)
        val record = collector.finish(ctx, analyzed.withRecord(applyHealth(run, analyzed.record)))
        log(
            "[run] ${run.bot}: ${record.outcome} (exit ${record.exitCode ?: "none"}, ${record.levelsDone} levels, ${record.durationMs / 1000}s)" +
                if (record.needsTriage) " NEEDS TRIAGE: ${record.triageReasons.joinToString("; ")}" else "",
        )
        localRun.parentFile?.let { pruneRuns(it, KEEP_RUNS) }
        return record
    }

    /** Copies report.json, unknown/ and last_*.png from the device run dir (events and stderr are already local). */
    private fun pullArtifacts(files: DeviceFiles, remoteRun: String, localRun: File) {
        val listing = runCatching { files.list(remoteRun) }.getOrElse {
            log("[run] cannot list $remoteRun: ${it.text}"); return
        }
        var total = 0L
        for ((rel, size) in listing) {
            if (rel == Runner.EVENTS_FILE || rel == Runner.STDERR_FILE || rel.startsWith(".")) continue
            if (size > MAX_PULL_FILE || total + size > MAX_PULL_TOTAL) {
                log("[run] skipped $rel ($size bytes): over the pull limit"); continue
            }
            try {
                val bytes = files.read("$remoteRun/$rel", MAX_PULL_FILE)
                val dest = File(localRun, rel)
                dest.parentFile?.mkdirs()
                dest.writeBytes(bytes)
                total += bytes.size
            } catch (e: Exception) {
                log("[run] cannot pull $rel: ${e.text}")
            }
        }
    }

    /** Counts the run toward the post-update health gate; an automatic rollback is recorded and triaged. */
    private fun applyHealth(run: Prepared.Run, rec: RunRecord): RunRecord {
        if (!config.healthCheck.enabled || run.installed.source == "bundled") return rec
        val v = HealthGate.verdict(config.healthCheck, rec)
        val ch = run.channel.id
        return when (val e = runCatching { store.recordRun(run.bot, run.channel, run.version, v) }.getOrElse {
            log("[health] ${run.bot}: cannot update health state: ${it.text}"); HealthEvent.NotTracked
        }) {
            HealthEvent.NotTracked -> rec
            is HealthEvent.Counted -> rec.also { log("[health] ${run.bot} ${run.version} ($ch): pending, ${e.consecutiveOk} clean / ${e.consecutiveFail} failed run(s) in a row") }
            HealthEvent.Promoted -> rec.also { log("[health] ${run.bot} ${run.version} ($ch): healthy") }
            is HealthEvent.RolledBack -> {
                log("[health] AUTO-ROLLBACK ${run.bot} ($ch): ${e.from} -> ${e.to} after ${config.healthCheck.maxFailuresBeforeRollback} failed run(s); ${e.from} is quarantined until a newer release is published")
                rec.copy(autoRolledBack = true, rolledBackFrom = e.from, rolledBackTo = e.to).withTriageReason("auto-rolled back ${e.from} -> ${e.to}")
            }
            is HealthEvent.CannotRollBack -> rec.also { log("[health] ${run.bot} ${run.version} ($ch): failure limit reached but no rollback: ${e.reason}") }
        }
    }

    /** One pass: every enabled bot (or `only`), one at a time on this phone. Reports triage afterwards when the fix loop is on. */
    fun runOnce(only: String?, cancel: AtomicBoolean, onLine: (LiveLine) -> Unit = {}): List<RunRecord> {
        val backend = backends.resolve(config.backend, config.suPath)
        log("[pass] backend: ${backend?.files?.label ?: "none (no root, no Shizuku)"}")
        val records = mutableListOf<RunRecord>()
        for (p in prepare(backend, only)) {
            if (cancel.get()) break
            when (p) {
                is Prepared.Skip -> log("[run] ${p.bot}: skipped: ${p.reason}")
                is Prepared.Run -> records += execute(p, backend ?: break, cancel, onLine)
            }
        }
        if (config.fixLoop.enabled) reportTriage(false)
        // Also when the fix loop is off or reporting failed: only runs that no longer wait for triage go.
        triage.pruneEvidence()
        return records
    }

    fun reportTriage(dryRun: Boolean): List<TriageOutcome> = try {
        triage.reportPending(dryRun)
    } catch (e: ManagerException) {
        log("[triage] ${e.text}")
        emptyList()
    }

    companion object {
        const val KEEP_RUNS = 30
        const val MAX_PULL_FILE = 32L shl 20
        const val MAX_PULL_TOTAL = 256L shl 20
        private val SEQ = AtomicLong(0)

        /** Sortable, unique run id: `20261206-153012-123-000007`. */
        fun newRunId(): String =
            SimpleDateFormat("yyyyMMdd-HHmmss-SSS", Locale.US).format(Date()) + "-%06d".format(SEQ.getAndIncrement())

        fun pruneRuns(dir: File, keep: Int) {
            val runs = dir.listFiles()?.filter { it.isDirectory }?.sortedBy { it.name } ?: return
            if (runs.size <= keep) return
            runs.take(runs.size - keep).forEach { it.deleteRecursively() }
        }
    }
}
