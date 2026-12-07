package com.botframework.manager.backend

import com.botframework.manager.core.BackendKind
import com.botframework.manager.core.ExecResult
import com.botframework.manager.core.PrivilegedShell
import com.botframework.manager.core.RawProcess
import com.botframework.manager.core.RootProbe
import java.io.InputStream
import java.util.concurrent.TimeUnit

/**
 * Root backend: every command is `<su> -c <cmd>`. The bot itself is started through one `su`
 * and then runs as uid 0, so it needs no nested su per device command (`--shell direct`).
 */
class RootShell(val su: String) : PrivilegedShell {
    override val kind = BackendKind.ROOT
    override val label = "root:$su"

    private fun start(cmd: String): java.lang.Process = ProcessBuilder(su, "-c", cmd).start()

    override fun exec(cmd: String, stdin: InputStream?, timeoutMs: Long, maxStdout: Long): ExecResult {
        val p = try {
            start(cmd)
        } catch (e: Exception) {
            return ExecResult(-1, ByteArray(0), "cannot start $su: ${e.message}")
        }
        if (stdin == null) runCatching { p.outputStream.close() }
        return Streams.complete(
            if (stdin != null) p.outputStream else null, stdin, p.inputStream, p.errorStream, timeoutMs, maxStdout,
            exitCode = { if (p.isAlive) null else p.exitValue() },
            kill = { p.destroyForcibly() },
        )
    }

    override fun spawn(cmd: String): RawProcess {
        val p = start(cmd)
        runCatching { p.outputStream.close() }
        return object : RawProcess {
            override val stdout: InputStream get() = p.inputStream
            override val stderr: InputStream get() = p.errorStream
            override fun exitCode(): Int? = if (p.isAlive) null else p.exitValue()
            override fun destroy() {
                p.destroy()
                if (!p.waitFor(2, TimeUnit.SECONDS)) p.destroyForcibly()
            }
        }
    }

    companion object {
        /** Probes the configured su, then su, mu_bak, /system/xbin/su, /sbin/su; returns the first that gives uid 0. */
        fun probe(userSu: String?, timeoutMs: Long = 20_000): String? = RootProbe.probe(userSu) { candidate ->
            try {
                val p = ProcessBuilder(candidate, "-c", "id -u").redirectErrorStream(true).start()
                runCatching { p.outputStream.close() }
                val r = Streams.complete(
                    null, null, p.inputStream, java.io.ByteArrayInputStream(ByteArray(0)), timeoutMs, 4096,
                    exitCode = { if (p.isAlive) null else p.exitValue() },
                    kill = { p.destroyForcibly() },
                )
                if (r.ok) r.text else null
            } catch (_: Exception) {
                null
            }
        }
    }
}
