package com.botframework.manager.core

import java.io.ByteArrayInputStream
import java.io.InputStream

/**
 * Privileged execution on the phone. A normal app uid cannot capture the screen, inject input or
 * exec from its data dir (Android 10+ W^X), so bots run either through root (`su`, uid 0) or
 * through Shizuku (shell uid 2000). Both reach a `sh` that can exec from `/data/local/tmp`.
 */
enum class BackendKind(val id: String) { ROOT("root"), SHIZUKU("shizuku") }

class ExecResult(val exitCode: Int, val stdout: ByteArray, val stderr: String) {
    val text: String get() = stdout.toString(Charsets.UTF_8)
    val ok: Boolean get() = exitCode == 0
}

/** A started privileged process (the bot launcher). */
interface RawProcess {
    val stdout: InputStream
    val stderr: InputStream
    fun exitCode(): Int?
    fun destroy()
}

/** `sh -c <cmd>` with root or shell-uid rights. */
interface PrivilegedShell {
    val kind: BackendKind
    /** Shown in the UI and in run records (`root:/system/xbin/mu_bak`, `shizuku`). */
    val label: String

    /** Runs `cmd` to completion. stdout is capped at `maxStdout` bytes (more fails). */
    fun exec(cmd: String, stdin: InputStream? = null, timeoutMs: Long = 120_000, maxStdout: Long = 64L shl 20): ExecResult

    /** Starts a long-running command. */
    fun spawn(cmd: String): RawProcess
}

object Sh {
    /** Single-quotes `s` for `sh` (`'` becomes `'\''`). */
    fun quote(s: String): String =
        if (s.isNotEmpty() && s.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it in "/._-=:+,@%" }) s
        else "'" + s.replace("'", "'\\''") + "'"
}

/** Where things live on the device, outside the app sandbox (root and shell can exec there). */
object RemoteLayout {
    const val BASE = "/data/local/tmp/bot-manager"
    fun versionDir(bot: String, version: String) = "$BASE/${Util.safeComponent(bot)}/${Util.safeComponent(version)}"
    fun runDir(bot: String, runId: String) = "$BASE/runs/${Util.safeComponent(bot)}/${Util.safeComponent(runId)}"
    fun persistentDir(bot: String) = "$BASE/persistent/${Util.safeComponent(bot)}/local"
    /** `rish`-compatible wrapper (`rish -c <cmd>` = `sh -c <cmd>`) for bots that only declare `shizuku`. */
    const val RISH_SHIM = "$BASE/bin/rish-shim"
    const val RISH_SHIM_BODY = "#!/system/bin/sh\nexec /system/bin/sh \"\$@\"\n"
    const val PID_FILE = ".bot.pid"
    const val LAUNCH_FILE = ".launch.sh"
}

/** How the bot reaches its device shell, given the backend that started it and the build's `shells`. */
sealed class ShellChoice {
    abstract val args: List<String>

    /** The bot already runs as root or shell: plain `sh`, no nested su per command. */
    object Direct : ShellChoice() {
        override val args = listOf("--shell", "direct")
        override fun toString() = "direct"
    }

    data class Su(val su: String) : ShellChoice() {
        override val args get() = listOf("--shell", "su", "--su", su)
    }

    data class Shizuku(val rish: String) : ShellChoice() {
        override val args get() = listOf("--shell", "shizuku", "--rish", rish)
    }

    companion object {
        /**
         * Root: `direct` (the bot process is uid 0, so the injector, heap oracle and config watch
         * all work without a nested su per command), else `su` with the probed binary, else the
         * rish shim (a root `sh`). Shizuku: `direct` (shell uid), else the rish shim; a build that
         * only knows `su` cannot run without root.
         */
        fun choose(kind: BackendKind, shells: List<String>, su: String?): ShellChoice? = when (kind) {
            BackendKind.ROOT -> when {
                "direct" in shells -> Direct
                "su" in shells && su != null -> Su(su)
                "shizuku" in shells -> Shizuku(RemoteLayout.RISH_SHIM)
                else -> null
            }
            BackendKind.SHIZUKU -> when {
                "direct" in shells -> Direct
                "shizuku" in shells -> Shizuku(RemoteLayout.RISH_SHIM)
                else -> null
            }
        }
    }
}

sealed class Gate {
    data class Run(val allowUntested: Boolean, val shell: ShellChoice) : Gate()
    data class Skip(val reason: String) : Gate()
}

object Gates {
    /** Contract gates (bot-contract.md manager rules) for one bot on this phone. */
    fun check(
        manifest: Manifest,
        backend: BackendKind?,
        su: String?,
        versionCode: Long?,
        allowUntested: Boolean,
        abis: List<String>,
    ): Gate {
        val p = manifest.local ?: return Gate.Skip("${manifest.name} has no android-local build")
        if (backend == null) return Gate.Skip("no root and no Shizuku permission: grant root, or start Shizuku and allow this app")
        if (manifest.rootRequired && backend != BackendKind.ROOT) {
            return Gate.Skip("${manifest.name} requires root and only Shizuku is available")
        }
        val shell = ShellChoice.choose(backend, p.shells, su)
            ?: return Gate.Skip("${manifest.name} supports shells ${p.shells}, none of which works with ${backend.id}")
        val abi = if (p.arch == "aarch64") "arm64-v8a" else "x86_64"
        if (abis.isNotEmpty() && abi !in abis) return Gate.Skip("${manifest.name} is built for ${p.arch}; this device supports $abis")
        return when {
            versionCode == null -> Gate.Skip("${manifest.packageName} is not installed")
            manifest.supportsVersionCode(versionCode) -> Gate.Run(false, shell)
            allowUntested -> Gate.Run(true, shell)
            else -> Gate.Skip("game versionCode $versionCode is not in ${manifest.versionCodes} (enable allow untested version to try it)")
        }
    }
}

object RootProbe {
    val CANDIDATES = listOf("su", "/system/xbin/mu_bak", "/system/xbin/su", "/sbin/su")

    /** Candidates in probe order: the configured su first, then the standard ones, without duplicates. */
    fun candidates(userSu: String?): List<String> = (listOfNotNull(userSu?.trim()?.ifEmpty { null }) + CANDIDATES).distinct()

    /** The first su whose `id -u` prints 0. `idU(su)` runs `<su> -c "id -u"` and returns stdout, or null. */
    fun probe(userSu: String?, idU: (String) -> String?): String? =
        candidates(userSu).firstOrNull { idU(it)?.trim()?.lines()?.lastOrNull { l -> l.isNotBlank() }?.trim() == "0" }
}

object ProcTree {
    /**
     * `pid` and all its descendants, from `ps -A -o PID,PPID` output (header and junk lines are
     * ignored). Children come before parents so a parent cannot respawn them.
     */
    fun descendants(psOutput: String, pid: Int): List<Int> {
        val children = HashMap<Int, MutableList<Int>>()
        for (line in psOutput.lines()) {
            val parts = line.trim().split(Regex("\\s+"))
            if (parts.size < 2) continue
            val p = parts[0].toIntOrNull() ?: continue
            val pp = parts[1].toIntOrNull() ?: continue
            children.getOrPut(pp) { mutableListOf() } += p
        }
        val out = mutableListOf<Int>()
        val seen = HashSet<Int>()
        fun walk(p: Int) {
            if (!seen.add(p)) return
            children[p]?.forEach(::walk)
            out += p
        }
        walk(pid)
        return out
    }
}

/** What a run needs on the device, as the privileged shell sees it. */
data class StagedBot(val exe: String, val assets: List<Pair<String, String>>)

data class LaunchSpec(
    val runDir: String,
    val program: String,
    val args: List<String>,
) {
    /** `sh` script: records its pid (the bot keeps it through `exec`), runs in the run dir. */
    fun script(): String = buildString {
        append("#!/system/bin/sh\n")
        append("cd ").append(Sh.quote(runDir)).append(" || exit 3\n")
        append("echo \$\$ > ").append(Sh.quote("$runDir/${RemoteLayout.PID_FILE}")).append('\n')
        append("exec ").append(Sh.quote(program))
        for (a in args) append(' ').append(Sh.quote(a))
        append('\n')
    }
}

/**
 * File and process operations on the device. [ShellDevice] does them through a privileged shell;
 * tests use an in-memory/local implementation.
 */
interface DeviceFiles {
    val backend: BackendKind
    val label: String
    fun mkdirs(path: String)
    /** SHA-256 of a device file, or null when it is missing. */
    fun sha256(path: String): String?
    /** Writes `input` to `path` through `<path>.tmp` + rename; mode 0755 or 0644. */
    fun writeFile(path: String, input: InputStream, executable: Boolean)
    /** Regular files directly in `dir` and in `dir/unknown`, as (relative path, size). */
    fun list(dir: String): List<Pair<String, Long>>
    fun read(path: String, maxBytes: Long): ByteArray
    fun removeTree(path: String)
    /** After staging: make what root created usable by a later shell-uid (Shizuku) run. */
    fun fixOwnership() {}
    fun start(spec: LaunchSpec): BotProcess
}

class ShellDevice(private val shell: PrivilegedShell) : DeviceFiles {
    override val backend get() = shell.kind
    override val label get() = shell.label

    private fun run(cmd: String, stdin: InputStream? = null, maxStdout: Long = 1L shl 20): ExecResult = shell.exec(cmd, stdin, maxStdout = maxStdout)

    private fun check(r: ExecResult, what: String): ExecResult {
        if (!r.ok) fail("$what failed (exit ${r.exitCode}): ${r.stderr.trim().take(300)}")
        return r
    }

    override fun mkdirs(path: String) {
        check(run("mkdir -p ${Sh.quote(path)} && chmod 0755 ${Sh.quote(path)}"), "mkdir $path")
    }

    override fun sha256(path: String): String? {
        val r = run("[ -f ${Sh.quote(path)} ] && sha256sum ${Sh.quote(path)}")
        if (!r.ok) return null
        return r.text.trim().split(Regex("\\s+")).firstOrNull()?.lowercase()?.takeIf(Util::isSha256Hex)
    }

    override fun writeFile(path: String, input: InputStream, executable: Boolean) {
        val tmp = "$path.tmp"
        val mode = if (executable) "0755" else "0644"
        check(run("cat > ${Sh.quote(tmp)} && chmod $mode ${Sh.quote(tmp)} && mv -f ${Sh.quote(tmp)} ${Sh.quote(path)}", input), "write $path")
    }

    override fun list(dir: String): List<Pair<String, Long>> {
        val d = Sh.quote(dir)
        val r = run("cd $d 2>/dev/null || exit 0; for f in * unknown/*; do [ -f \"\$f\" ] && [ ! -L \"\$f\" ] && echo \"\$(wc -c < \"\$f\") \$f\"; done; exit 0")
        return parseListing(r.text)
    }

    override fun read(path: String, maxBytes: Long): ByteArray =
        check(run("cat ${Sh.quote(path)}", maxStdout = maxBytes), "read $path").stdout

    override fun removeTree(path: String) {
        require(path.startsWith(RemoteLayout.BASE + "/")) { "refusing to remove $path" }
        run("rm -rf ${Sh.quote(path)}")
    }

    override fun fixOwnership() {
        if (shell.kind == BackendKind.ROOT) run("chown -R 2000:2000 ${Sh.quote(RemoteLayout.BASE)}")
    }

    override fun start(spec: LaunchSpec): BotProcess {
        mkdirs(spec.runDir)
        val launcher = "${spec.runDir}/${RemoteLayout.LAUNCH_FILE}"
        writeFile(launcher, ByteArrayInputStream(spec.script().toByteArray()), executable = true)
        val p = shell.spawn(launchCommand(shell.kind, launcher))
        return object : BotProcess {
            override val stdout get() = p.stdout
            override val stderr get() = p.stderr
            override fun exitCode() = p.exitCode()
            override fun killTree() {
                runCatching { killTree(spec.runDir) }
                p.destroy()
            }
        }
    }

    /** Kills the bot (pid from its pid file) and every descendant, children first. */
    private fun killTree(runDir: String) {
        val r = run("cat ${Sh.quote("$runDir/${RemoteLayout.PID_FILE}")}; echo ---; ps -A -o PID,PPID")
        val (pidText, ps) = r.text.split("---", limit = 2).let { it[0] to it.getOrElse(1) { "" } }
        val pid = pidText.trim().toIntOrNull() ?: return
        val pids = ProcTree.descendants(ps, pid)
        if (pids.isNotEmpty()) run("kill -9 ${pids.joinToString(" ")} 2>/dev/null; exit 0")
    }

    companion object {
        /**
         * How the bot is started. A root bot runs in the global (init) mount namespace: KernelSU's
         * default "Inherited" profile would keep it in this app's namespace, where Android 11+
         * app-data isolation hides every other app's `/data/data` (the game's files look missing).
         * Falls back to a plain start when `nsenter` is missing or refused. `exec` keeps the pid
         * the launcher records.
         */
        fun launchCommand(kind: BackendKind, launcher: String): String {
            val l = Sh.quote(launcher)
            return if (kind == BackendKind.ROOT) {
                "if nsenter -t 1 -m -- true 2>/dev/null; then exec nsenter -t 1 -m -- sh $l; else exec sh $l; fi"
            } else {
                "sh $l"
            }
        }

        /** Parses `<size> <relative path>` lines; drops anything that is not a safe top-level or `unknown/` name. */
        fun parseListing(text: String): List<Pair<String, Long>> = text.lines().mapNotNull { line ->
            val t = line.trim()
            val sp = t.indexOf(' ')
            if (sp <= 0) return@mapNotNull null
            val size = t.substring(0, sp).toLongOrNull() ?: return@mapNotNull null
            val rel = t.substring(sp + 1)
            val parts = rel.split('/')
            val ok = when (parts.size) {
                1 -> Util.isSafeFileName(parts[0])
                2 -> parts[0] == "unknown" && Util.isSafeFileName(parts[1])
                else -> false
            }
            if (ok) rel to size else null
        }
    }
}

object BotArgs {
    /** The contract command line for `android-local` (bot-contract.md, Invocation). */
    fun build(
        shell: ShellChoice,
        inputMode: String?,
        remoteRunDir: String,
        maxLevels: Long?,
        allowUntested: Boolean,
        assets: List<Pair<String, String>>,
        persistent: Pair<String, String>?,
        extraArgs: List<String>,
        targetLevel: Long? = null,
    ): List<String> {
        val a = mutableListOf("--platform", Manifest.PLATFORM, "--device", "local")
        a += shell.args
        inputMode?.let { a += listOf("--input-mode", it) }
        a += listOf("--artifacts", remoteRunDir, "--report", "$remoteRunDir/${Runner.REPORT_FILE}")
        maxLevels?.let { a += listOf("--max-levels", it.toString()) }
        // Only when set: bots built before the flag existed reject it as unknown.
        targetLevel?.takeIf { it > 0 }?.let { a += listOf("--target-level", it.toString()) }
        if (allowUntested) a += "--allow-untested-version"
        for ((flag, path) in assets) a += listOf(flag, path)
        persistent?.let { a += listOf(it.first, it.second) }
        a += extraArgs
        return a
    }
}
