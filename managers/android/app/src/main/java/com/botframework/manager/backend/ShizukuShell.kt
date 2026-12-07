package com.botframework.manager.backend

import android.content.ComponentName
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.IBinder
import android.os.ParcelFileDescriptor
import com.botframework.manager.BuildConfig
import com.botframework.manager.core.BackendKind
import com.botframework.manager.core.ExecResult
import com.botframework.manager.core.PrivilegedShell
import com.botframework.manager.core.RawProcess
import com.botframework.manager.shizuku.IShellService
import com.botframework.manager.shizuku.ShellService
import rikka.shizuku.Shizuku
import java.io.InputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Shizuku state for the UI and for backend selection. */
enum class ShizukuState { NOT_RUNNING, TOO_OLD, NO_PERMISSION, READY }

/**
 * Non-root backend: commands run in a Shizuku user service with shell uid (2000), which can use
 * screencap, input and the `app_process` injector, and exec from `/data/local/tmp`.
 */
class ShizukuShell private constructor(private val service: IShellService) : PrivilegedShell {
    override val kind = BackendKind.SHIZUKU
    override val label = "shizuku"

    private class Started(val svc: IShellService, val handle: Int) {
        fun pipe(get: (Int) -> ParcelFileDescriptor?): ParcelFileDescriptor? = get(handle)
        fun exitCode(): Int? = try {
            svc.exitCode(handle).takeIf { it != ShellService.RUNNING }
        } catch (_: Exception) {
            -1 // the service died: treat the process as gone
        }
    }

    private fun start(cmd: String): Started = Started(service, service.start(cmd))

    override fun exec(cmd: String, stdin: InputStream?, timeoutMs: Long, maxStdout: Long): ExecResult {
        val s = try {
            start(cmd)
        } catch (e: Exception) {
            return ExecResult(-1, ByteArray(0), "Shizuku service: ${e.message}")
        }
        try {
            val inFd = s.pipe(service::stdinPipe)
            val outFd = s.pipe(service::stdoutPipe) ?: return ExecResult(-1, ByteArray(0), "no stdout pipe")
            val errFd = s.pipe(service::stderrPipe) ?: return ExecResult(-1, ByteArray(0), "no stderr pipe")
            val inStream = inFd?.let { ParcelFileDescriptor.AutoCloseOutputStream(it) }
            if (stdin == null) runCatching { inStream?.close() }
            return Streams.complete(
                if (stdin != null) inStream else null, stdin,
                ParcelFileDescriptor.AutoCloseInputStream(outFd), ParcelFileDescriptor.AutoCloseInputStream(errFd),
                timeoutMs, maxStdout,
                exitCode = s::exitCode,
                kill = { runCatching { service.kill(s.handle) } },
            )
        } finally {
            runCatching { service.release(s.handle) }
        }
    }

    override fun spawn(cmd: String): RawProcess {
        val s = start(cmd)
        runCatching { s.pipe(service::stdinPipe)?.close() }
        val out = ParcelFileDescriptor.AutoCloseInputStream(s.pipe(service::stdoutPipe) ?: error("no stdout pipe"))
        val err = ParcelFileDescriptor.AutoCloseInputStream(s.pipe(service::stderrPipe) ?: error("no stderr pipe"))
        return object : RawProcess {
            override val stdout: InputStream = out
            override val stderr: InputStream = err
            override fun exitCode(): Int? = s.exitCode()
            override fun destroy() {
                runCatching { service.kill(s.handle) }
                runCatching { service.release(s.handle) }
            }
        }
    }

    companion object {
        const val PERMISSION_REQUEST = 4201

        fun state(): ShizukuState = try {
            when {
                !Shizuku.pingBinder() -> ShizukuState.NOT_RUNNING
                Shizuku.isPreV11() || Shizuku.getVersion() < 11 -> ShizukuState.TOO_OLD
                Shizuku.checkSelfPermission() != PackageManager.PERMISSION_GRANTED -> ShizukuState.NO_PERMISSION
                else -> ShizukuState.READY
            }
        } catch (_: Throwable) {
            ShizukuState.NOT_RUNNING
        }

        private val args by lazy {
            Shizuku.UserServiceArgs(ComponentName(BuildConfig.APPLICATION_ID, ShellService::class.java.name))
                .daemon(false)
                .processNameSuffix("shell")
                .debuggable(BuildConfig.DEBUG)
                .version(BuildConfig.VERSION_CODE)
        }

        @Volatile
        private var bound: IShellService? = null

        private val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
                bound = binder?.takeIf { it.pingBinder() }?.let { IShellService.Stub.asInterface(it) }
                latch?.countDown()
            }

            override fun onServiceDisconnected(name: ComponentName?) {
                bound = null
            }
        }

        @Volatile
        private var latch: CountDownLatch? = null

        /**
         * Binds the user service (Shizuku starts it as shell uid) and waits for it. Call from a
         * background thread; the connection callback arrives on the main thread.
         */
        @Synchronized
        fun connect(timeoutMs: Long = 15_000): ShizukuShell? {
            if (state() != ShizukuState.READY) return null
            bound?.takeIf { it.asBinder().pingBinder() }?.let { return ShizukuShell(it) }
            val l = CountDownLatch(1)
            latch = l
            try {
                Shizuku.bindUserService(args, connection)
            } catch (_: Throwable) {
                return null
            }
            l.await(timeoutMs, TimeUnit.MILLISECONDS)
            return bound?.let { ShizukuShell(it) }
        }
    }
}
