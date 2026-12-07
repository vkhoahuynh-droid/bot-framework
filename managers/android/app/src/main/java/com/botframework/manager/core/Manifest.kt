package com.botframework.manager.core

/**
 * `bot.json` (protocols/bot-contract.md, schema 1) as the Android manager reads it. Same checks
 * as the Windows manager, but for the `android-local` platform and its `shells`.
 */
data class PlatformFile(
    val file: String,
    val sha256: String,
    val size: Long,
    val arch: String,
    val shells: List<String>,
)

data class AssetFile(
    val name: String,
    val file: String,
    val sha256: String,
    val size: Long,
    val platforms: List<String>,
    val arg: String,
)

/** One file the Android manager needs: the executable (`arg == null`) or an asset. */
data class FileRef(
    val label: String,
    val file: String,
    val sha256: String,
    val size: Long,
    val arg: String?,
)

data class Manifest(
    val schema: Long,
    val name: String,
    val version: String,
    val protocol: Long,
    val minManagerVersion: String,
    val packageName: String,
    val versionCodes: List<Long>,
    val root: String,
    val platforms: Map<String, PlatformFile>,
    val assets: List<AssetFile>,
) {
    val rootRequired: Boolean get() = root == "required"

    fun supportsVersionCode(code: Long): Boolean = versionCodes.contains(code)

    val local: PlatformFile? get() = platforms[PLATFORM]

    /** Contract checks plus the manager gates. Returns every problem found (empty = valid). */
    fun validate(managerVersion: String): List<String> {
        val errors = mutableListOf<String>()
        if (schema != SCHEMA) errors += "schema $schema is not supported (this manager reads schema $SCHEMA)"
        if (protocol != PROTOCOL) errors += "protocol $protocol is not supported (this manager speaks protocol $PROTOCOL)"
        if (name.isEmpty() || !name.all { it in 'a'..'z' || it in '0'..'9' || it == '-' }) {
            errors += "name \"$name\" must match [a-z0-9-]+"
        }
        if (SemVer.parse(version) == null) errors += "version \"$version\" is not SemVer"
        val min = SemVer.parse(minManagerVersion)
        val me = SemVer.parse(managerVersion)
        when {
            min == null -> errors += "minManagerVersion \"$minManagerVersion\" is not SemVer"
            me != null && min > me -> errors += "needs manager $minManagerVersion or newer (this is $managerVersion)"
        }
        if (!isPackageName(packageName)) errors += "package \"$packageName\" is not an Android package"
        if (versionCodes.isEmpty() || versionCodes.any { it <= 0 } ||
            versionCodes.zipWithNext().any { (a, b) -> a >= b }
        ) errors += "versionCodes must be non-empty, positive and strictly ascending"
        if (root !in listOf("optional", "required", "unused")) {
            errors += "root \"$root\" must be optional, required or unused"
        }
        val p = platforms[PLATFORM]
        if (p == null) {
            errors += "no $PLATFORM build in this release"
        } else {
            checkFile("platforms.$PLATFORM", p.file, p.sha256, p.size, errors)
            if (p.arch !in listOf("x86_64", "aarch64")) errors += "platforms.$PLATFORM.arch \"${p.arch}\" is not supported"
            if (p.shells.isEmpty()) errors += "platforms.$PLATFORM.shells must list su, shizuku and/or direct"
            p.shells.filter { it !in SHELLS }.forEach { errors += "platforms.$PLATFORM.shells has unknown shell \"$it\"" }
        }
        val names = mutableListOf<String>()
        assets.forEachIndexed { i, a ->
            if (PLATFORM !in a.platforms) return@forEachIndexed
            val label = "assets[$i]"
            checkFile(label, a.file, a.sha256, a.size, errors)
            if (!isFlag(a.arg) || a.arg in MANAGER_FLAGS) {
                errors += "$label.arg \"${a.arg}\" must be a bot flag the manager does not set itself"
            }
            names += a.file
        }
        p?.let { names += it.file }
        if (names.toSet().size != names.size) errors += "file names must be unique"
        if (names.any { it == MANIFEST_FILE }) errors += "$MANIFEST_FILE is a reserved file name"
        return errors
    }

    /** The executable first, then the assets that list `android-local`. */
    fun localFiles(): List<FileRef> {
        val out = mutableListOf<FileRef>()
        platforms[PLATFORM]?.let { out += FileRef("platforms.$PLATFORM", it.file, it.sha256, it.size, null) }
        assets.forEachIndexed { i, a ->
            if (PLATFORM in a.platforms) out += FileRef("assets[$i] ${a.name}", a.file, a.sha256, a.size, a.arg)
        }
        return out
    }

    companion object {
        const val SCHEMA = 1L
        const val PROTOCOL = 1L
        const val PLATFORM = "android-local"
        const val MANIFEST_FILE = "bot.json"
        val SHELLS = listOf("su", "shizuku", "direct")

        /** Flags the manager sets itself; an asset may not take them over. */
        val MANAGER_FLAGS = listOf(
            "--platform", "--device", "--adb", "--shell", "--su", "--rish", "--input-mode",
            "--artifacts", "--max-levels", "--target-level", "--report", "--allow-untested-version", "--help", "--version",
        )

        fun parse(bytes: ByteArray): Manifest = try {
            fromJson(Json.parseObject(bytes.toString(Charsets.UTF_8)))
        } catch (e: Json.ParseException) {
            fail("bot.json is not a valid manifest: ${e.text}")
        }

        /** Strict on types of known keys, ignores unknown keys (contract rule). */
        fun fromJson(m: Map<String, Any?>): Manifest {
            fun need(ok: Boolean, what: String) {
                if (!ok) fail("bot.json is not a valid manifest: $what")
            }
            fun s(map: Map<String, Any?>, k: String, where: String): String =
                map.str(k) ?: fail("bot.json is not a valid manifest: $where$k must be a string")
            fun n(map: Map<String, Any?>, k: String, where: String): Long {
                val v = map.long(k) ?: fail("bot.json is not a valid manifest: $where$k must be an integer")
                need(v >= 0, "$where$k must not be negative")
                return v
            }
            val codes = m.list("versionCodes") ?: fail("bot.json is not a valid manifest: versionCodes must be an array")
            need(codes.all { it is Long }, "versionCodes must hold integers")
            val platformsJson = m.obj("platforms") ?: fail("bot.json is not a valid manifest: platforms must be an object")
            val platforms = LinkedHashMap<String, PlatformFile>()
            for ((id, v) in platformsJson) {
                @Suppress("UNCHECKED_CAST")
                val pm = v as? Map<String, Any?> ?: fail("bot.json is not a valid manifest: platforms.$id must be an object")
                val where = "platforms.$id."
                val shells = if (pm.containsKey("shells")) {
                    pm.strings("shells") ?: fail("bot.json is not a valid manifest: ${where}shells must be strings")
                } else emptyList()
                platforms[id] = PlatformFile(s(pm, "file", where), s(pm, "sha256", where), n(pm, "size", where), s(pm, "arch", where), shells)
            }
            val assets = (m["assets"] ?: emptyList<Any?>()).let { raw ->
                val l = raw as? List<*> ?: fail("bot.json is not a valid manifest: assets must be an array")
                l.mapIndexed { i, item ->
                    @Suppress("UNCHECKED_CAST")
                    val am = item as? Map<String, Any?> ?: fail("bot.json is not a valid manifest: assets[$i] must be an object")
                    val where = "assets[$i]."
                    AssetFile(
                        s(am, "name", where), s(am, "file", where), s(am, "sha256", where), n(am, "size", where),
                        am.strings("platforms") ?: fail("bot.json is not a valid manifest: ${where}platforms must be strings"),
                        s(am, "arg", where),
                    )
                }
            }
            return Manifest(
                schema = n(m, "schema", ""),
                name = s(m, "name", ""),
                version = s(m, "version", ""),
                protocol = n(m, "protocol", ""),
                minManagerVersion = s(m, "minManagerVersion", ""),
                packageName = s(m, "package", ""),
                versionCodes = codes.map { it as Long },
                root = s(m, "root", ""),
                platforms = platforms,
                assets = assets,
            )
        }

        private fun checkFile(label: String, file: String, sha256: String, size: Long, errors: MutableList<String>) {
            if (!Util.isSafeFileName(file)) errors += "$label.file \"$file\" must be a bare file name"
            if (!Util.isSha256Hex(sha256)) errors += "$label.sha256 must be 64 lowercase hex characters"
            if (size <= 0) errors += "$label.size must be positive"
        }

        private fun isFlag(s: String): Boolean =
            s.length > 2 && s.startsWith("--") && !s.startsWith("---") &&
                s.substring(2).all { it in 'a'..'z' || it in '0'..'9' || it == '-' }

        fun isPackageName(s: String): Boolean {
            val parts = s.split('.')
            return parts.size >= 2 && parts.all { p ->
                p.isNotEmpty() && (p[0] in 'a'..'z' || p[0] in 'A'..'Z') &&
                    p.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '_' }
            }
        }
    }
}
