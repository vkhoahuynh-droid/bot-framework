package com.botframework.manager.core

import java.io.File
import java.io.FileOutputStream
import java.io.ByteArrayOutputStream

/**
 * Installed bot versions: `<data>/store/<bot>/versions/<version>/` plus `state.json`, in the
 * app's private storage. Same layout and rules as the Windows manager's `store` module:
 * a version is downloaded into `staging/`, every file is checked against the manifest's size and
 * SHA-256, then the folder is renamed into `versions/` and `state.json` is switched atomically.
 * Each channel keeps `current` and `previous` (for rollback), a health gate and a quarantine list.
 */
sealed class Health : JsonWritable {
    object Healthy : Health() {
        override fun toJson(): Any? = linkedMapOf("state" to "healthy")
        override fun toString() = "Healthy"
    }

    data class Pending(val consecutiveOk: Long, val consecutiveFail: Long, val installedTs: Long) : Health() {
        override fun toJson(): Any? = linkedMapOf(
            "state" to "pending", "consecutive_ok" to consecutiveOk, "consecutive_fail" to consecutiveFail, "installed_ts" to installedTs,
        )
    }

    companion object {
        fun fromJson(m: Map<String, Any?>?): Health = when (m?.str("state")) {
            "pending" -> Pending(m.long("consecutive_ok") ?: 0, m.long("consecutive_fail") ?: 0, m.long("installed_ts") ?: 0)
            else -> Healthy
        }
    }
}

data class QuarantinedVersion(val version: String, val reason: String, val ts: Long) : JsonWritable {
    override fun toJson(): Any? = linkedMapOf("version" to version, "reason" to reason, "ts" to ts)
}

data class ChannelState(
    val current: String? = null,
    val previous: String? = null,
    val tag: String? = null,
    val updatedTs: Long = 0,
    val health: Health = Health.Healthy,
    val quarantined: List<QuarantinedVersion> = emptyList(),
) : JsonWritable {
    override fun toJson(): Any? = linkedMapOf(
        "current" to current, "previous" to previous, "tag" to tag, "updated_ts" to updatedTs,
        "health" to health, "quarantined" to quarantined,
    )

    companion object {
        fun fromJson(m: Map<String, Any?>): ChannelState = ChannelState(
            current = m.str("current"),
            previous = m.str("previous"),
            tag = m.str("tag"),
            updatedTs = m.long("updated_ts") ?: 0,
            health = Health.fromJson(m.obj("health")),
            quarantined = (m.list("quarantined") ?: emptyList()).mapNotNull { q ->
                @Suppress("UNCHECKED_CAST")
                (q as? Map<String, Any?>)?.let { QuarantinedVersion(it.str("version") ?: return@mapNotNull null, it.str("reason") ?: "", it.long("ts") ?: 0) }
            },
        )
    }
}

data class BotState(val bot: String, val channels: Map<String, ChannelState> = emptyMap()) : JsonWritable {
    override fun toJson(): Any? = linkedMapOf("bot" to bot, "channels" to channels.toSortedMap())

    companion object {
        fun fromJson(m: Map<String, Any?>, bot: String): BotState = BotState(
            bot = m.str("bot") ?: bot,
            channels = (m.obj("channels") ?: emptyMap()).mapNotNull { (k, v) ->
                @Suppress("UNCHECKED_CAST")
                (v as? Map<String, Any?>)?.let { k to ChannelState.fromJson(it) }
            }.toMap(),
        )
    }
}

/** How one finished run counts toward the health gate. */
sealed class Verdict {
    object Ok : Verdict() { override fun toString() = "Ok" }
    data class Fail(val reason: String) : Verdict()
    /** Says nothing about the bot version (device problem, cancelled, game not supported...). */
    object Neutral : Verdict() { override fun toString() = "Neutral" }
}

sealed class HealthEvent {
    object NotTracked : HealthEvent() { override fun toString() = "NotTracked" }
    data class Counted(val consecutiveOk: Long, val consecutiveFail: Long) : HealthEvent()
    object Promoted : HealthEvent() { override fun toString() = "Promoted" }
    data class RolledBack(val from: String, val to: String) : HealthEvent()
    data class CannotRollBack(val reason: String) : HealthEvent()
}

sealed class SyncOutcome {
    object NoRelease : SyncOutcome() { override fun toString() = "NoRelease" }
    data class UpToDate(val version: String) : SyncOutcome()
    data class Installed(val version: String, val previous: String?) : SyncOutcome()
    /** The newest release was rolled back automatically before; it is not installed again. */
    data class Quarantined(val version: String) : SyncOutcome()
}

/** A verified version ready to run: executable + `(flag, file)` per asset. */
data class Installed(
    val version: String,
    val dir: File,
    val manifest: Manifest,
    val exe: File,
    val assets: List<Pair<String, File>>,
    /** `release` or `bundled`. A bundled executable runs straight from nativeLibraryDir. */
    val source: String = "release",
)

object HealthGate {
    /**
     * Classifies a run for the health gate (same rules as the Windows manager):
     * protocol violations always fail (except on a spawn error); `timeout` fails only when the
     * run was unproductive (a stall, or the wall limit with no level done); outcomes in
     * `rollback_on_outcomes` fail; `ok` passes; everything else is neutral.
     */
    fun verdict(cfg: HealthCheckConfig, rec: RunRecord): Verdict {
        if (rec.protocolWarnings.isNotEmpty() && rec.outcome != "spawn_error") {
            return Verdict.Fail("protocol violations: ${rec.protocolWarnings.joinToString("; ")}")
        }
        val listed = rec.outcome in cfg.rollbackOnOutcomes
        if (rec.outcome == "timeout") {
            val productive = rec.timeout == "wall" && rec.levelsDone > 0
            return when {
                productive -> Verdict.Ok
                listed -> Verdict.Fail("timeout (${rec.timeout ?: "?"})")
                else -> Verdict.Neutral
            }
        }
        if (listed) return Verdict.Fail("outcome ${rec.outcome}")
        return if (rec.outcome == "ok") Verdict.Ok else Verdict.Neutral
    }
}

class Store(dataDir: File, private val managerVersion: String, private var health: HealthCheckConfig = HealthCheckConfig()) {
    private val root = File(dataDir, "store")
    private val lock = Any()

    fun withHealthCheck(h: HealthCheckConfig): Store = also { health = h }

    fun botDir(bot: String) = File(root, bot)
    fun versionDir(bot: String, version: String) = File(File(botDir(bot), "versions"), version)
    private fun statePath(bot: String) = File(botDir(bot), "state.json")

    fun loadState(bot: String): BotState = try {
        BotState.fromJson(Json.parseObject(statePath(bot).readText()), bot)
    } catch (e: Exception) {
        BotState(bot)
    }

    private fun saveState(state: BotState) {
        try {
            Util.writeAtomic(statePath(state.bot), Json.pretty(state))
        } catch (e: java.io.IOException) {
            fail("cannot write ${statePath(state.bot)}: ${e.text}")
        }
    }

    /** Reads and checks an installed version: manifest valid, every android-local file present with the right size and SHA-256. */
    fun verifyVersion(bot: String, version: String): Installed {
        if (SemVer.parse(version) == null) fail("\"$version\" is not a version")
        val dir = versionDir(bot, version)
        val bytes = try {
            File(dir, Manifest.MANIFEST_FILE).readBytes()
        } catch (e: java.io.IOException) {
            fail("$bot $version: no ${Manifest.MANIFEST_FILE}")
        }
        val manifest = Manifest.parse(bytes)
        val errors = manifest.validate(managerVersion)
        if (errors.isNotEmpty()) fail("$bot $version: ${errors.joinToString("; ")}")
        if (manifest.name != bot || manifest.version != version) fail("$bot $version: manifest says ${manifest.name} ${manifest.version}")
        var exe: File? = null
        val assets = mutableListOf<Pair<String, File>>()
        for (f in manifest.localFiles()) {
            val path = File(dir, f.file)
            try {
                checkFile(path, f.size, f.sha256)
            } catch (e: ManagerException) {
                fail("$bot $version: ${e.text}")
            }
            if (f.arg == null) exe = path else assets += f.arg to path
        }
        return Installed(version, dir, manifest, exe ?: fail("no android-local executable"), assets)
    }

    /** The verified `current` version of a channel. */
    fun installed(bot: String, channel: Channel): Installed {
        val current = loadState(bot).channels[channel.id]?.current
            ?: fail("$bot has no installed ${channel.id} version (run sync)")
        return verifyVersion(bot, current)
    }

    /** Installs the newest release of `channel` if it is not already current. */
    fun sync(bot: BotConfig, channel: Channel, source: ReleaseSource): SyncOutcome {
        val releases = source.listReleases(bot.repo)
        val release = Releases.select(releases, channel) ?: return SyncOutcome.NoRelease
        val manifestAsset = release.asset(Manifest.MANIFEST_FILE) ?: fail("release has no bot.json")
        val buf = ByteArrayOutputStream()
        source.download(bot.repo, manifestAsset, buf, MAX_MANIFEST_BYTES)
        val manifestBytes = buf.toByteArray()
        val manifest = try {
            Manifest.parse(manifestBytes)
        } catch (e: ManagerException) {
            fail("${bot.name} ${release.tagName}: ${e.text}")
        }
        val errors = manifest.validate(managerVersion)
        if (errors.isNotEmpty()) fail("${bot.name} ${release.tagName}: ${errors.joinToString("; ")}")
        if (manifest.name != bot.name) fail("${bot.name} ${release.tagName}: manifest is for bot \"${manifest.name}\"")
        val version = manifest.version
        val ch = loadState(bot.name).channels[channel.id]
        if (ch?.current == version && runCatching { verifyVersion(bot.name, version) }.isSuccess) {
            return SyncOutcome.UpToDate(version)
        }
        if (ch != null && ch.quarantined.any { it.version == version }) return SyncOutcome.Quarantined(version)

        val target = versionDir(bot.name, version)
        val alreadyGood = target.isDirectory && runCatching { verifyVersion(bot.name, version) }.getOrNull()?.let {
            Util.sha256File(File(it.dir, Manifest.MANIFEST_FILE)) == Util.sha256Hex(manifestBytes)
        } == true
        if (!alreadyGood) downloadVersion(bot, release, manifest, manifestBytes, source, target)
        val previous = activate(bot.name, channel, version, release.tagName)
        gc(bot.name)
        return SyncOutcome.Installed(version, previous)
    }

    private fun downloadVersion(bot: BotConfig, release: Release, manifest: Manifest, manifestBytes: ByteArray, source: ReleaseSource, target: File) {
        val stagingRoot = File(botDir(bot.name), "staging")
        Util.deleteRecursively(stagingRoot) // leftovers of an interrupted sync
        val staging = File(stagingRoot, "${manifest.version}-${Util.nowMs()}")
        if (!staging.mkdirs()) fail("cannot create $staging")
        try {
            for (f in manifest.localFiles()) {
                val asset = release.asset(f.file) ?: fail("${f.label}: ${f.file} is not attached to ${release.tagName}")
                if (asset.size != f.size) fail("${f.file}: release asset is ${asset.size} bytes, manifest says ${f.size}")
                val path = File(staging, f.file)
                FileOutputStream(path).use { out ->
                    source.download(bot.repo, asset, out, f.size)
                    out.flush()
                    out.fd.sync()
                }
                checkFile(path, f.size, f.sha256)
            }
            Util.writeAtomic(File(staging, Manifest.MANIFEST_FILE), manifestBytes)
            if (target.exists()) {
                target.deleteRecursively()
                if (target.exists()) fail("cannot replace broken $target")
            }
            target.parentFile?.mkdirs()
            if (!staging.renameTo(target)) fail("cannot move into $target")
            verifyVersion(bot.name, manifest.version)
        } catch (e: Exception) {
            if (target.exists() && runCatching { verifyVersion(bot.name, manifest.version) }.isFailure) target.deleteRecursively()
            throw if (e is ManagerException) e else ManagerException(e.text)
        } finally {
            Util.deleteRecursively(stagingRoot)
        }
    }

    /** Makes `version` current for `channel`; the old current becomes previous. Returns it. */
    private fun activate(bot: String, channel: Channel, version: String, tag: String?): String? = synchronized(lock) {
        val state = loadState(bot)
        val old = state.channels[channel.id] ?: ChannelState()
        var ch = old
        if (old.current != version) {
            val newV = SemVer.parse(version)
            ch = ch.copy(
                previous = old.current,
                current = version,
                health = if (health.enabled) Health.Pending(0, 0, Util.nowMs()) else Health.Healthy,
                // Quarantine entries older than the new version can no longer be selected.
                quarantined = ch.quarantined.filter { q -> val v = SemVer.parse(q.version); v == null || newV == null || v >= newV },
            )
        }
        ch = ch.copy(tag = tag, updatedTs = Util.nowMs())
        saveState(state.copy(bot = bot, channels = state.channels + (channel.id to ch)))
        old.current?.takeIf { it != version }
    }

    /** Swaps current and previous after re-verifying the previous version. Returns (from, to). */
    private fun swapToPrevious(bot: String, channel: Channel, ch: ChannelState): Pair<ChannelState, Pair<String, String>> {
        val previous = ch.previous ?: fail("$bot ${channel.id} has no previous version")
        try {
            verifyVersion(bot, previous)
        } catch (e: ManagerException) {
            fail("cannot roll back: ${e.text}")
        }
        val current = ch.current ?: ""
        val next = ch.copy(
            current = previous,
            previous = current.ifEmpty { null },
            tag = null,
            updatedTs = Util.nowMs(),
            // The version rolled back to ran before; it is not put through the gate again.
            health = Health.Healthy,
        )
        return next to (current to previous)
    }

    /** Manual rollback: swaps `current` and `previous` of a channel. Returns (from, to). */
    fun rollback(bot: String, channel: Channel): Pair<String, String> = synchronized(lock) {
        val state = loadState(bot)
        val ch = state.channels[channel.id] ?: fail("$bot has no ${channel.id} install")
        val (next, swapped) = swapToPrevious(bot, channel, ch)
        saveState(state.copy(channels = state.channels + (channel.id to next)))
        swapped
    }

    /** Counts a finished run of `version` toward the gate; on the failure limit rolls back and quarantines. */
    fun recordRun(bot: String, channel: Channel, version: String, verdict: Verdict): HealthEvent = synchronized(lock) {
        if (!health.enabled || verdict == Verdict.Neutral) return HealthEvent.NotTracked
        val state = loadState(bot)
        val ch = state.channels[channel.id] ?: return HealthEvent.NotTracked
        val pending = ch.health as? Health.Pending ?: return HealthEvent.NotTracked
        if (ch.current != version) return HealthEvent.NotTracked
        val (ok, failCount) = if (verdict == Verdict.Ok) (pending.consecutiveOk + 1) to 0L else 0L to (pending.consecutiveFail + 1)
        val (next, event) = when {
            ok >= health.minSuccessRuns -> ch.copy(health = Health.Healthy) to HealthEvent.Promoted
            failCount >= health.maxFailuresBeforeRollback -> {
                val reason = (verdict as? Verdict.Fail)?.let { "$failCount consecutive failed runs, last: ${it.reason}" } ?: ""
                try {
                    val (swapped, fromTo) = swapToPrevious(bot, channel, ch)
                    val q = swapped.quarantined.filter { it.version != fromTo.first } + QuarantinedVersion(fromTo.first, reason, Util.nowMs())
                    swapped.copy(quarantined = q) to HealthEvent.RolledBack(fromTo.first, fromTo.second)
                } catch (e: ManagerException) {
                    ch.copy(health = Health.Pending(ok, failCount, pending.installedTs)) to HealthEvent.CannotRollBack(e.text)
                }
            }
            else -> ch.copy(health = Health.Pending(ok, failCount, pending.installedTs)) to HealthEvent.Counted(ok, failCount)
        }
        saveState(state.copy(channels = state.channels + (channel.id to next)))
        event
    }

    /** Clears quarantine for one version, or for all versions of the channel. Returns the versions removed. */
    fun unquarantine(bot: String, channel: Channel, version: String?): List<String> = synchronized(lock) {
        val state = loadState(bot)
        val ch = state.channels[channel.id] ?: return emptyList()
        val removed = ch.quarantined.filter { version == null || it.version == version }.map { it.version }
        if (removed.isNotEmpty()) {
            saveState(state.copy(channels = state.channels + (channel.id to ch.copy(quarantined = ch.quarantined.filter { it.version !in removed }))))
        }
        removed
    }

    /** Removes versions no channel references. */
    fun gc(bot: String) {
        val keep = loadState(bot).channels.values.flatMap { listOfNotNull(it.current, it.previous) }.toSet()
        File(botDir(bot), "versions").listFiles()?.forEach { if (it.name !in keep) it.deleteRecursively() }
    }

    fun versionsOnDisk(bot: String): List<String> =
        File(botDir(bot), "versions").listFiles()?.map { it.name }?.sorted() ?: emptyList()

    companion object {
        const val MAX_MANIFEST_BYTES = 1L shl 20

        fun checkFile(path: File, size: Long, sha256: String) {
            val name = path.name
            if (!path.isFile) fail("$name is missing")
            if (path.length() != size) fail("$name is ${path.length()} bytes, manifest says $size")
            val actual = Util.sha256File(path)
            if (actual != sha256) fail("$name SHA-256 $actual does not match the manifest")
        }
    }
}
