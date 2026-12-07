package com.botframework.manager.core

import java.io.ByteArrayInputStream
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.io.PipedInputStream
import java.io.PipedOutputStream
import java.nio.file.Files
import java.util.Collections
import java.util.concurrent.atomic.AtomicBoolean

fun tempDir(name: String): File = Files.createTempDirectory("bm-$name").toFile().also { it.deleteOnExit() }

const val TOKEN = "ghp_FAKEtokenFAKEtokenFAKEtoken0123"

/** In-memory GitHub Releases: assets carry their bytes by id. Newest release first, like GitHub. */
class FakeSource : ReleaseSource {
    val releases = Collections.synchronizedList(mutableListOf<Release>())
    val blobs = HashMap<Long, ByteArray>()
    val downloads = Collections.synchronizedList(mutableListOf<String>())
    private var nextId = 1L

    fun add(tag: String, prerelease: Boolean, published: String, files: List<Pair<String, ByteArray>>, draft: Boolean = false) {
        val assets = files.map { (n, b) ->
            val id = nextId++
            blobs[id] = b
            ReleaseAsset(id, n, b.size.toLong())
        }
        releases.add(0, Release(nextId++, tag, draft, prerelease, published, assets))
    }

    fun setBlob(tag: String, name: String, bytes: ByteArray) {
        val r = releases.first { it.tagName == tag }
        blobs[r.asset(name)!!.id] = bytes
    }

    override fun listReleases(repo: String): List<Release> = releases.toList()

    override fun download(repo: String, asset: ReleaseAsset, out: OutputStream, maxBytes: Long): Long {
        downloads += asset.name
        val b = blobs[asset.id] ?: fail("no blob ${asset.id}")
        return Util.copyLimited(ByteArrayInputStream(b), out, maxBytes)
    }
}

object Releases4Test {
    /** Release files for a fake bot version: bot.json plus the android-local binary, injector jar and a Windows exe. */
    fun files(name: String, version: String, exe: ByteArray = "elf $version".toByteArray(), shells: List<String> = listOf("su", "shizuku"), root: String = "optional"): List<Pair<String, ByteArray>> {
        val bin = "$name-$version-android-aarch64"
        val jar = "$name-inject-$version.jar"
        val jarBody = "jar $version".toByteArray()
        val manifest = linkedMapOf(
            "schema" to 1, "name" to name, "version" to version, "protocol" to 1, "minManagerVersion" to "0.1.0",
            "package" to "com.example.game", "versionCodes" to listOf(300871), "root" to root,
            "platforms" to linkedMapOf(
                "windows-adb" to linkedMapOf("file" to "$name-$version-windows-x86_64.exe", "sha256" to "a".repeat(64), "size" to 9, "arch" to "x86_64"),
                "android-local" to linkedMapOf("file" to bin, "sha256" to Util.sha256Hex(exe), "size" to exe.size, "arch" to "aarch64", "shells" to shells),
            ),
            "assets" to listOf(linkedMapOf(
                "name" to "injector", "file" to jar, "sha256" to Util.sha256Hex(jarBody), "size" to jarBody.size,
                "platforms" to listOf("windows-adb", "android-local"), "arg" to "--injector-jar",
            )),
        )
        return listOf(
            "bot.json" to Json.pretty(manifest).toByteArray(),
            bin to exe,
            jar to jarBody,
            // The Windows exe is attached but never downloaded by the Android manager.
            "$name-$version-windows-x86_64.exe" to "winexe!!!".toByteArray(),
        )
    }

    fun publish(src: FakeSource, name: String, version: String, pre: Boolean, published: String) =
        src.add("v$version", pre, published, files(name, version))
}

fun botConfig(name: String = "fillwords", channel: Channel = Channel.STABLE, persistent: String? = null) =
    BotConfig(name = name, repo = "o/$name", channel = channel, persistentDataDir = persistent)

/** In-memory GitHub writes with failure injection. */
class FakeGitHub(private val token: Boolean = true) : GitHubWrite {
    val drafts = mutableListOf<Release>()
    val uploads = mutableListOf<Triple<String, String, ByteArray>>() // repo, name, bytes
    val labels = mutableListOf<Pair<String, String>>()
    val issues = mutableListOf<Triple<String, Issue, String>>() // repo, issue, title
    val closed = mutableSetOf<Long>()
    val comments = mutableListOf<Triple<String, Long, String>>()
    val deleted = mutableListOf<Long>()
    var failUploads = false
    private var id = 100L

    override fun hasToken() = token
    override fun findDraftRelease(repo: String, tag: String) = drafts.firstOrNull { it.tagName == tag }
    override fun createDraftRelease(repo: String, tag: String, name: String, body: String): Release =
        Release(id++, tag, true, true, null, emptyList()).also { drafts += it }
    override fun deleteAsset(repo: String, assetId: Long) { deleted += assetId }
    override fun uploadAsset(repo: String, releaseId: Long, name: String, contentType: String, bytes: ByteArray): ReleaseAsset {
        if (failUploads) fail("upload $name to $repo: HTTP 500")
        uploads += Triple(repo, name, bytes)
        val a = ReleaseAsset(id++, name, bytes.size.toLong())
        val i = drafts.indexOfFirst { it.id == releaseId }
        if (i >= 0) drafts[i] = drafts[i].copy(assets = drafts[i].assets + a)
        return a
    }
    override fun ensureLabel(repo: String, name: String, color: String, description: String) { labels += repo to name }
    override fun openIssues(repo: String, label: String) =
        issues.filter { it.first == repo && it.second.number !in closed }.map { it.second }
    override fun createIssue(repo: String, title: String, body: String, labels: List<String>): Issue {
        val n = (issues.size + 1).toLong()
        val issue = Issue(n, "https://github.com/$repo/issues/$n", body, false)
        issues += Triple(repo, issue, title)
        return issue
    }
    override fun commentIssue(repo: String, number: Long, body: String) { comments += Triple(repo, number, body) }
}

/**
 * A scripted bot process: writes stdout lines (after optional delays), then exits with `exit`,
 * or hangs until killed when `exit` is null. Killing gives exit code 137.
 */
class FakeProcess(
    private val lines: List<String>,
    private val exit: Int?,
    private val stderrText: String = "",
    private val lineDelayMs: Long = 0,
    private val repeatForever: Boolean = false,
    private val beforeExit: () -> Unit = {},
) : BotProcess {
    private val outPipe = PipedOutputStream()
    override val stdout: InputStream = PipedInputStream(outPipe, 1 shl 16)
    override val stderr: InputStream = ByteArrayInputStream(stderrText.toByteArray())
    @Volatile private var code: Int? = null
    val killed = AtomicBoolean(false)

    init {
        Thread {
            try {
                do {
                    for (l in lines) {
                        if (killed.get()) break
                        if (lineDelayMs > 0) Thread.sleep(lineDelayMs)
                        outPipe.write((l + "\n").toByteArray())
                        outPipe.flush()
                    }
                } while (repeatForever && !killed.get())
                if (exit != null && !killed.get()) {
                    beforeExit()
                    outPipe.close()
                    code = exit
                }
                // A hanging bot keeps its stdout open until it is killed.
                while (exit == null && !killed.get()) Thread.sleep(20)
            } catch (_: Exception) {
            }
        }.apply { isDaemon = true; start() }
    }

    override fun exitCode(): Int? = code

    override fun killTree() {
        if (killed.compareAndSet(false, true)) {
            runCatching { outPipe.close() }
            code = 137
        }
    }
}

/** Device files backed by a local folder (tests): `/data/local/tmp/...` maps under `root`. */
class LocalDevice(private val root: File, override val backend: BackendKind = BackendKind.ROOT, val launch: (LaunchSpec, File) -> BotProcess) : DeviceFiles {
    override val label = "fake:${backend.id}"
    val written = mutableListOf<String>()
    fun local(path: String) = File(root, path.removePrefix("/"))
    override fun mkdirs(path: String) { local(path).mkdirs() }
    override fun sha256(path: String): String? = local(path).takeIf { it.isFile }?.let(Util::sha256File)
    override fun writeFile(path: String, input: InputStream, executable: Boolean) {
        written += path
        val f = local(path); f.parentFile?.mkdirs(); f.writeBytes(input.readBytes())
    }
    override fun list(dir: String): List<Pair<String, Long>> {
        val d = local(dir)
        val out = mutableListOf<Pair<String, Long>>()
        d.listFiles()?.filter { it.isFile }?.forEach { out += it.name to it.length() }
        File(d, "unknown").listFiles()?.filter { it.isFile }?.forEach { out += "unknown/${it.name}" to it.length() }
        return out
    }
    override fun read(path: String, maxBytes: Long) = local(path).readBytes()
    override fun removeTree(path: String) { local(path).deleteRecursively() }
    override fun start(spec: LaunchSpec): BotProcess = launch(spec, local(spec.runDir))
}

class FakeDevice(var codes: Map<String, Long> = mapOf("com.example.game" to 300871L), override val abis: List<String> = listOf("arm64-v8a")) : DeviceInfo {
    override fun versionCode(packageName: String) = codes[packageName]
    override val deviceName = "Test Phone"
}

/** A shell that records commands and answers from rules (first rule whose key is in the command). */
class RecordingShell(override val kind: BackendKind = BackendKind.ROOT, private val rules: List<Pair<String, ExecResult>> = emptyList()) : PrivilegedShell {
    override val label = "rec"
    val commands = mutableListOf<String>()
    val stdins = mutableListOf<ByteArray?>()
    override fun exec(cmd: String, stdin: InputStream?, timeoutMs: Long, maxStdout: Long): ExecResult {
        commands += cmd
        stdins += stdin?.readBytes()
        return rules.firstOrNull { cmd.contains(it.first) }?.second ?: ExecResult(0, ByteArray(0), "")
    }
    override fun spawn(cmd: String): RawProcess {
        commands += "spawn:$cmd"
        return object : RawProcess {
            override val stdout: InputStream = ByteArrayInputStream(ByteArray(0))
            override val stderr: InputStream = ByteArrayInputStream(ByteArray(0))
            override fun exitCode() = 0
            override fun destroy() {}
        }
    }
}

fun ok(text: String = "") = ExecResult(0, text.toByteArray(), "")
