package com.botframework.manager.backend

import com.botframework.manager.core.ExecResult
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.TimeUnit

/** Runs a command to completion given its stdio, with a timeout and capped output. */
internal object Streams {
    fun complete(
        stdin: OutputStream?,
        input: InputStream?,
        stdout: InputStream,
        stderr: InputStream,
        timeoutMs: Long,
        maxStdout: Long,
        exitCode: () -> Int?,
        kill: () -> Unit,
    ): ExecResult {
        val out = ByteArrayOutputStream()
        val err = ByteArrayOutputStream()
        var overflow = false
        val feeder = Thread {
            try {
                stdin?.use { o -> input?.copyTo(o, 64 * 1024) }
            } catch (_: IOException) {
            }
        }.apply { isDaemon = true; start() }
        val outReader = Thread {
            try {
                stdout.use { i ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        val n = i.read(buf)
                        if (n < 0) break
                        if (out.size() + n > maxStdout) {
                            overflow = true; kill(); break
                        }
                        out.write(buf, 0, n)
                    }
                }
            } catch (_: IOException) {
            }
        }.apply { isDaemon = true; start() }
        val errReader = Thread {
            try {
                stderr.use { i ->
                    val buf = ByteArray(8 * 1024)
                    while (true) {
                        val n = i.read(buf)
                        if (n < 0) break
                        if (err.size() < 64 * 1024) err.write(buf, 0, minOf(n, 64 * 1024 - err.size()))
                    }
                }
            } catch (_: IOException) {
            }
        }.apply { isDaemon = true; start() }

        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMs)
        var code: Int? = null
        while (code == null && System.nanoTime() < deadline) {
            code = exitCode()
            if (code == null) Thread.sleep(10)
        }
        if (code == null) {
            kill()
            outReader.join(2_000)
            errReader.join(2_000)
            return ExecResult(-1, out.toByteArray(), "timed out after ${timeoutMs}ms\n" + err.toString(Charsets.UTF_8.name()))
        }
        outReader.join(5_000)
        errReader.join(5_000)
        feeder.join(1_000)
        if (overflow) return ExecResult(-1, ByteArray(0), "output larger than $maxStdout bytes")
        return ExecResult(code, out.toByteArray(), err.toString(Charsets.UTF_8.name()))
    }
}
