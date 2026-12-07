package com.botframework.manager.shizuku

import android.os.ParcelFileDescriptor
import android.os.Process
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import kotlin.system.exitProcess

/**
 * Shizuku user service: runs in a process Shizuku starts with shell uid (2000). It starts
 * `sh -c <cmd>` processes and hands their stdio back to the app as pipes. It holds no state
 * beyond the processes it started and never touches the GitHub token.
 */
class ShellService : IShellService.Stub() {
    private class Entry(
        val process: java.lang.Process,
        var stdin: ParcelFileDescriptor?,
        var stdout: ParcelFileDescriptor?,
        var stderr: ParcelFileDescriptor?,
    )

    private val entries = ConcurrentHashMap<Int, Entry>()
    private val next = AtomicInteger(1)

    override fun destroy() {
        entries.values.forEach { runCatching { it.process.destroyForcibly() } }
        exitProcess(0)
    }

    override fun exit() = destroy()

    override fun uid(): Int = Process.myUid()

    override fun start(cmd: String): Int {
        val p = ProcessBuilder("/system/bin/sh", "-c", cmd).start()
        val inPipe = ParcelFileDescriptor.createPipe() // [read, write]
        val outPipe = ParcelFileDescriptor.createPipe()
        val errPipe = ParcelFileDescriptor.createPipe()
        pump("stdin", ParcelFileDescriptor.AutoCloseInputStream(inPipe[0]), p.outputStream)
        pump("stdout", p.inputStream, ParcelFileDescriptor.AutoCloseOutputStream(outPipe[1]))
        pump("stderr", p.errorStream, ParcelFileDescriptor.AutoCloseOutputStream(errPipe[1]))
        val id = next.getAndIncrement()
        entries[id] = Entry(p, inPipe[1], outPipe[0], errPipe[0])
        return id
    }

    private fun pump(name: String, input: InputStream, out: OutputStream) {
        Thread({
            try {
                input.use { i -> out.use { o -> i.copyTo(o, 64 * 1024) } }
            } catch (_: Exception) {
            }
        }, "shell-$name").apply { isDaemon = true }.start()
    }

    private fun entry(handle: Int) = entries[handle] ?: throw IllegalArgumentException("no process $handle")

    // Returned descriptors are closed on this side after they are written to the reply.
    override fun stdinPipe(handle: Int): ParcelFileDescriptor? = entry(handle).let { e -> e.stdin.also { e.stdin = null } }
    override fun stdoutPipe(handle: Int): ParcelFileDescriptor? = entry(handle).let { e -> e.stdout.also { e.stdout = null } }
    override fun stderrPipe(handle: Int): ParcelFileDescriptor? = entry(handle).let { e -> e.stderr.also { e.stderr = null } }

    override fun exitCode(handle: Int): Int = try {
        entry(handle).process.exitValue()
    } catch (_: IllegalThreadStateException) {
        RUNNING
    }

    override fun kill(handle: Int) {
        entries[handle]?.process?.destroyForcibly()
    }

    override fun release(handle: Int) {
        entries.remove(handle)?.let { e ->
            listOfNotNull(e.stdin, e.stdout, e.stderr).forEach { runCatching { it.close() } }
        }
    }

    companion object {
        const val RUNNING = Int.MIN_VALUE
    }
}
