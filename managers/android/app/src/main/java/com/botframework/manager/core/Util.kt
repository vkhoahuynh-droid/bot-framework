package com.botframework.manager.core

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest

object Util {
    fun nowMs(): Long = System.currentTimeMillis()

    fun sha256Hex(bytes: ByteArray): String = hex(MessageDigest.getInstance("SHA-256").digest(bytes))

    fun sha256File(f: File): String {
        val md = MessageDigest.getInstance("SHA-256")
        f.inputStream().use { input ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                md.update(buf, 0, n)
            }
        }
        return hex(md.digest())
    }

    fun hex(b: ByteArray): String {
        val sb = StringBuilder(b.size * 2)
        for (x in b) {
            val v = x.toInt() and 0xff
            sb.append("0123456789abcdef"[v ushr 4]).append("0123456789abcdef"[v and 15])
        }
        return sb.toString()
    }

    fun isSha256Hex(s: String): Boolean = s.length == 64 && s.all { it in '0'..'9' || it in 'a'..'f' }

    /**
     * A bare file name: no separators, no `..`, no drive letter, no control characters, and not
     * `.`/`..`. Used for manifest file names and for anything a bot wrote that we copy.
     */
    fun isSafeFileName(name: String): Boolean =
        name.isNotEmpty() && name.length <= 255 && name != "." && name != ".." &&
            !name.contains("..") && name.trim() == name &&
            name.none { it == '/' || it == '\\' || it == ':' || Character.isISOControl(it) }

    /** Same rule as the Windows manager: `127.0.0.1:16480` -> `127.0.0.1_16480`. */
    fun safeComponent(s: String): String {
        val out = s.map { if ((it in 'a'..'z') || (it in 'A'..'Z') || (it in '0'..'9') || it == '.' || it == '-' || it == '_') it else '_' }
            .joinToString("")
        return if (out.isEmpty() || out.all { it == '.' }) "_" else out
    }

    /** Write to `<path>.tmp`, fsync, rename: readers never see a partial file. */
    fun writeAtomic(path: File, bytes: ByteArray) {
        path.parentFile?.mkdirs()
        val tmp = File(path.path + ".tmp")
        FileOutputStream(tmp).use { out ->
            out.write(bytes)
            out.flush()
            out.fd.sync()
        }
        if (!tmp.renameTo(path)) {
            // Windows (unit tests) cannot rename over an existing file.
            if (path.exists() && !path.delete()) throw IOException("cannot replace $path")
            if (!tmp.renameTo(path)) throw IOException("cannot rename $tmp to $path")
        }
    }

    fun writeAtomic(path: File, text: String) = writeAtomic(path, text.toByteArray(Charsets.UTF_8))

    /** Copies at most `maxBytes`, failing on more. Returns bytes copied. */
    fun copyLimited(input: InputStream, out: OutputStream, maxBytes: Long): Long {
        val buf = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            total += n
            if (total > maxBytes) throw IOException("download is larger than the expected $maxBytes bytes")
            out.write(buf, 0, n)
        }
        return total
    }

    fun deleteRecursively(f: File) {
        if (f.exists()) f.deleteRecursively()
    }
}

/** Errors the manager reports as text (like the Windows manager's `Result<_, String>`). */
class ManagerException(message: String) : Exception(message)

fun fail(message: String): Nothing = throw ManagerException(message)

/** Runs `block` and turns any exception into a message string. */
inline fun <T> attempt(block: () -> T): Result<T> = try {
    Result.success(block())
} catch (e: ManagerException) {
    Result.failure(e)
} catch (e: IOException) {
    Result.failure(ManagerException(e.message ?: e.toString()))
} catch (e: Json.ParseException) {
    Result.failure(ManagerException(e.message ?: e.toString()))
}

val Throwable.text: String get() = message ?: toString()
