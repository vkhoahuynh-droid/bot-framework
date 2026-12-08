package com.botframework.manager.core

/**
 * Android manager configuration (`<filesDir>/config.json`). Keys are snake_case and mirror the
 * Windows `manager.json` where they overlap. Unknown keys are refused so typos fail loudly.
 * The GitHub token is never part of this file (see the app's SecretStore).
 */
enum class Channel(val id: String) {
    STABLE("stable"), BETA("beta");

    companion object {
        fun parse(s: String): Channel? = entries.firstOrNull { it.id == s }
    }
}

/** Which privileged backend runs bots: auto (root first, then Shizuku), or one of them only. */
enum class BackendPreference(val id: String) {
    AUTO("auto"), ROOT("root"), SHIZUKU("shizuku");

    companion object {
        fun parse(s: String): BackendPreference? = entries.firstOrNull { it.id == s }
    }
}

data class BotConfig(
    val name: String,
    val repo: String,
    val channel: Channel = Channel.STABLE,
    val enabled: Boolean = true,
    /** `release`: GitHub Releases. `bundled`: `libbot_<name>.so` + `assets/bundled/<name>/` in the APK. */
    val source: String = "release",
    val maxLevels: Long? = null,
    /** In-game level to reach and stop at (`--target-level`); null or 0 = no target. */
    val targetLevel: Long? = null,
    val inputMode: String? = null,
    val maxRunSecs: Long? = null,
    val stallTimeoutSecs: Long? = null,
    val persistentDataDir: String? = null,
    val extraArgs: List<String> = emptyList(),
) : JsonWritable {
    override fun toJson(): Any? = linkedMapOf<String, Any?>(
        "name" to name, "repo" to repo, "channel" to channel.id, "enabled" to enabled, "source" to source,
    ).apply {
        maxLevels?.let { put("max_levels", it) }
        targetLevel?.let { put("target_level", it) }
        inputMode?.let { put("input_mode", it) }
        maxRunSecs?.let { put("max_run_secs", it) }
        stallTimeoutSecs?.let { put("stall_timeout_secs", it) }
        persistentDataDir?.let { put("persistent_data_dir", it) }
        if (extraArgs.isNotEmpty()) put("extra_args", extraArgs)
    }
}

data class FixLoopConfig(
    val enabled: Boolean = false,
    val diagnosticsRepo: String? = null,
    val draftReleaseTag: String = "diagnostics",
    val issueLabels: List<String> = listOf("bot-failure"),
    val dedupWindowSecs: Long = 86_400,
    val maxBundleBytes: Long = 10L * 1024 * 1024,
) : JsonWritable {
    val queueLabel: String get() = issueLabels.firstOrNull() ?: "bot-failure"

    override fun toJson(): Any? = linkedMapOf<String, Any?>(
        "enabled" to enabled,
        "diagnostics_repo" to diagnosticsRepo,
        "draft_release_tag" to draftReleaseTag,
        "issue_labels" to issueLabels,
        "dedup_window_secs" to dedupWindowSecs,
        "max_bundle_bytes" to maxBundleBytes,
    )
}

data class HealthCheckConfig(
    val enabled: Boolean = true,
    val minSuccessRuns: Long = 1,
    val maxFailuresBeforeRollback: Long = 2,
    val rollbackOnOutcomes: List<String> = listOf("error", "bad_args", "stuck", "timeout"),
) : JsonWritable {
    override fun toJson(): Any? = linkedMapOf<String, Any?>(
        "enabled" to enabled,
        "min_success_runs" to minSuccessRuns,
        "max_failures_before_rollback" to maxFailuresBeforeRollback,
        "rollback_on_outcomes" to rollbackOnOutcomes,
    )
}

data class ManagerConfig(
    val bots: List<BotConfig> = emptyList(),
    val apiBase: String = DEFAULT_API_BASE,
    val backend: BackendPreference = BackendPreference.AUTO,
    /** su binary tried first (`/system/xbin/mu_bak` on MuMu). */
    val suPath: String? = null,
    val allowUntestedVersion: Boolean = false,
    /** Defaults for bots that do not set their own. */
    val maxLevels: Long? = null,
    val maxRunSecs: Long = 14_400,
    val stallTimeoutSecs: Long = 600,
    /** Scheduler: one pass over all enabled bots at most every this many minutes. */
    val scheduleIntervalMinutes: Long = 180,
    val pollIntervalSecs: Long = 900,
    /** A manual Run (Dashboard) first syncs the bots it is about to run, best effort. */
    val syncBeforeRun: Boolean = true,
    val fixLoop: FixLoopConfig = FixLoopConfig(),
    val healthCheck: HealthCheckConfig = HealthCheckConfig(),
) : JsonWritable {
    fun bot(name: String): BotConfig? = bots.firstOrNull { it.name == name }

    fun maxRunSecsFor(b: BotConfig) = b.maxRunSecs ?: maxRunSecs
    fun stallTimeoutSecsFor(b: BotConfig) = b.stallTimeoutSecs ?: stallTimeoutSecs
    fun maxLevelsFor(b: BotConfig) = b.maxLevels ?: maxLevels

    override fun toJson(): Any? = linkedMapOf<String, Any?>(
        "bots" to bots,
        "api_base" to apiBase,
        "backend" to backend.id,
        "su_path" to suPath,
        "allow_untested_version" to allowUntestedVersion,
        "max_levels" to maxLevels,
        "max_run_secs" to maxRunSecs,
        "stall_timeout_secs" to stallTimeoutSecs,
        "schedule_interval_minutes" to scheduleIntervalMinutes,
        "poll_interval_secs" to pollIntervalSecs,
        "sync_before_run" to syncBeforeRun,
        "fix_loop" to fixLoop,
        "health_check" to healthCheck,
    )

    fun toJsonText(): String = Json.pretty(this)

    /** Every problem found (empty = valid). An empty bot list is allowed (fresh install). */
    fun validate(): List<String> {
        val errors = mutableListOf<String>()
        val names = HashSet<String>()
        for (b in bots) {
            val p = "bots[${b.name}]"
            if (b.name.isEmpty() || !b.name.all { it in 'a'..'z' || it in '0'..'9' || it == '-' }) errors += "$p: name must match [a-z0-9-]+"
            if (!names.add(b.name)) errors += "$p: duplicate bot name"
            if (!isRepo(b.repo)) errors += "$p: repo must be owner/repo"
            if (b.source !in listOf("release", "bundled")) errors += "$p: source must be release or bundled"
            b.inputMode?.let { if (it !in listOf("auto", "inject", "root-evdev", "adb")) errors += "$p: input_mode must be auto, inject, root-evdev or adb" }
            for (a in b.extraArgs) {
                val flag = a.substringBefore('=')
                if (flag in Manifest.MANAGER_FLAGS) errors += "$p: extra_args may not set $flag (the manager sets it)"
            }
            b.persistentDataDir?.let {
                if (!it.startsWith("--") || it in Manifest.MANAGER_FLAGS) errors += "$p: persistent_data_dir must be a bot flag such as --level-pack-dir"
            }
            if ((b.maxRunSecs ?: 1) <= 0 || (b.stallTimeoutSecs ?: 1) <= 0) errors += "$p: max_run_secs and stall_timeout_secs must be positive"
            if ((b.maxLevels ?: 0) < 0) errors += "$p: max_levels must not be negative"
            if ((b.targetLevel ?: 0) !in 0..MAX_TARGET_LEVEL) errors += "$p: target_level must be between 0 and $MAX_TARGET_LEVEL"
        }
        if (!(apiBase.startsWith("https://") || apiBase.startsWith("http://"))) errors += "api_base must be an http(s) URL"
        suPath?.let { if (!isSafeSu(it)) errors += "su_path must be a plain path such as /system/xbin/mu_bak" }
        if ((maxLevels ?: 0) < 0) errors += "max_levels must not be negative"
        if (maxRunSecs <= 0 || stallTimeoutSecs <= 0) errors += "max_run_secs and stall_timeout_secs must be positive"
        if (scheduleIntervalMinutes < 1) errors += "schedule_interval_minutes must be at least 1"
        if (pollIntervalSecs < 60) errors += "poll_interval_secs must be at least 60"
        fixLoop.diagnosticsRepo?.let { if (!isRepo(it)) errors += "fix_loop.diagnostics_repo must be owner/repo" }
        val t = fixLoop.draftReleaseTag
        if (t.isEmpty() || t.length > 100 || t.startsWith('.') || t.startsWith('-') ||
            !t.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '.' || it == '_' || it == '-' }
        ) errors += "fix_loop.draft_release_tag must match [A-Za-z0-9._-]+"
        if (fixLoop.issueLabels.isEmpty()) errors += "fix_loop.issue_labels is empty"
        for (l in fixLoop.issueLabels) {
            if (l.isBlank() || l.trim() != l || l.length > 50 || l.contains(',') || l.any { Character.isISOControl(it) }) {
                errors += "fix_loop.issue_labels: \"$l\" must be 1-50 characters, no commas"
            }
        }
        if (fixLoop.maxBundleBytes !in (64L * 1024)..(1L shl 30)) errors += "fix_loop.max_bundle_bytes must be between 65536 and 1073741824"
        if (fixLoop.dedupWindowSecs < 0) errors += "fix_loop.dedup_window_secs must not be negative"
        if (healthCheck.minSuccessRuns < 1) errors += "health_check.min_success_runs must be at least 1"
        if (healthCheck.maxFailuresBeforeRollback < 1) errors += "health_check.max_failures_before_rollback must be at least 1"
        for (o in healthCheck.rollbackOnOutcomes) {
            if (o == "ok" || o !in RUN_OUTCOMES) errors += "health_check.rollback_on_outcomes: \"$o\" is not a failure outcome"
        }
        return errors
    }

    companion object {
        const val DEFAULT_API_BASE = "https://api.github.com"
        /** `--target-level` is a u32 in the bot contract. */
        const val MAX_TARGET_LEVEL = 4_294_967_295L
        /** Outcomes a run record can have (contract exit names plus the manager's own). */
        val RUN_OUTCOMES = listOf(
            "ok", "error", "bad_args", "device", "stuck", "unsupported_game", "root_required",
            "timeout", "cancelled", "spawn_error",
        )

        fun isRepo(s: String): Boolean {
            val parts = s.split('/')
            return parts.size == 2 && parts.all { p ->
                p.isNotEmpty() && p != "." && p != ".." &&
                    p.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '-' || it == '_' || it == '.' }
            }
        }

        fun isSafeSu(s: String): Boolean = s.isNotEmpty() && s.length < 200 && !s.contains("..") &&
            s.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '/' || it == '_' || it == '.' || it == '-' }

        /** Parses and validates; throws [ManagerException] listing every problem. */
        fun parse(text: String): ManagerConfig {
            val m = try {
                Json.parseObject(text)
            } catch (e: Json.ParseException) {
                fail("config is not valid JSON: ${e.text}")
            }
            val errors = mutableListOf<String>()
            val cfg = fromJson(m, errors)
            errors += cfg.validate()
            if (errors.isNotEmpty()) fail(errors.joinToString("; "))
            return cfg
        }

        private fun unknownKeys(where: String, m: Map<String, Any?>, known: Set<String>, errors: MutableList<String>) {
            m.keys.filter { it !in known }.forEach { errors += "$where: unknown key \"$it\"" }
        }

        private class Reader(val where: String, val m: Map<String, Any?>, val errors: MutableList<String>) {
            fun <T> typed(k: String, conv: (Any) -> T?, what: String): T? {
                val v = m[k] ?: return null
                return conv(v) ?: run { errors += "$where$k must be $what"; null }
            }
            fun str(k: String) = typed(k, { it as? String }, "a string")
            fun long(k: String) = typed(k, { (it as? Long) }, "an integer")
            fun bool(k: String) = typed(k, { it as? Boolean }, "true or false")
            fun strings(k: String) = typed(k, { v -> (v as? List<*>)?.takeIf { l -> l.all { it is String } }?.map { it as String } }, "a list of strings")
            @Suppress("UNCHECKED_CAST")
            fun obj(k: String) = typed(k, { it as? Map<String, Any?> }, "an object")
        }

        fun fromJson(m: Map<String, Any?>, errors: MutableList<String>): ManagerConfig {
            unknownKeys("config", m, setOf(
                "bots", "api_base", "backend", "su_path", "allow_untested_version", "max_levels", "max_run_secs",
                "stall_timeout_secs", "schedule_interval_minutes", "poll_interval_secs", "sync_before_run", "fix_loop",
                "health_check",
            ), errors)
            val r = Reader("", m, errors)
            val bots = mutableListOf<BotConfig>()
            (m["bots"] as? List<*>)?.forEachIndexed { i, raw ->
                @Suppress("UNCHECKED_CAST")
                val bm = raw as? Map<String, Any?>
                if (bm == null) {
                    errors += "bots[$i] must be an object"; return@forEachIndexed
                }
                unknownKeys("bots[$i]", bm, setOf(
                    "name", "repo", "channel", "enabled", "source", "max_levels", "target_level", "input_mode", "max_run_secs",
                    "stall_timeout_secs", "persistent_data_dir", "extra_args",
                ), errors)
                val br = Reader("bots[$i].", bm, errors)
                val channel = br.str("channel")?.let { Channel.parse(it) ?: run { errors += "bots[$i].channel must be stable or beta"; null } }
                bots += BotConfig(
                    name = br.str("name") ?: run { errors += "bots[$i].name is required"; "" },
                    repo = br.str("repo") ?: run { errors += "bots[$i].repo is required"; "" },
                    channel = channel ?: Channel.STABLE,
                    enabled = br.bool("enabled") ?: true,
                    source = br.str("source") ?: "release",
                    maxLevels = br.long("max_levels"),
                    targetLevel = br.long("target_level"),
                    inputMode = br.str("input_mode"),
                    maxRunSecs = br.long("max_run_secs"),
                    stallTimeoutSecs = br.long("stall_timeout_secs"),
                    persistentDataDir = br.str("persistent_data_dir"),
                    extraArgs = br.strings("extra_args") ?: emptyList(),
                )
            } ?: run { if (m.containsKey("bots")) errors += "bots must be a list" }
            val fl = r.obj("fix_loop")?.let { fm ->
                unknownKeys("fix_loop", fm, setOf("enabled", "diagnostics_repo", "draft_release_tag", "issue_labels", "dedup_window_secs", "max_bundle_bytes"), errors)
                val f = Reader("fix_loop.", fm, errors)
                val d = FixLoopConfig()
                FixLoopConfig(
                    enabled = f.bool("enabled") ?: d.enabled,
                    diagnosticsRepo = f.str("diagnostics_repo")?.ifBlank { null },
                    draftReleaseTag = f.str("draft_release_tag") ?: d.draftReleaseTag,
                    issueLabels = f.strings("issue_labels") ?: d.issueLabels,
                    dedupWindowSecs = f.long("dedup_window_secs") ?: d.dedupWindowSecs,
                    maxBundleBytes = f.long("max_bundle_bytes") ?: d.maxBundleBytes,
                )
            } ?: FixLoopConfig()
            val hc = r.obj("health_check")?.let { hm ->
                unknownKeys("health_check", hm, setOf("enabled", "min_success_runs", "max_failures_before_rollback", "rollback_on_outcomes"), errors)
                val h = Reader("health_check.", hm, errors)
                val d = HealthCheckConfig()
                HealthCheckConfig(
                    enabled = h.bool("enabled") ?: d.enabled,
                    minSuccessRuns = h.long("min_success_runs") ?: d.minSuccessRuns,
                    maxFailuresBeforeRollback = h.long("max_failures_before_rollback") ?: d.maxFailuresBeforeRollback,
                    rollbackOnOutcomes = h.strings("rollback_on_outcomes") ?: d.rollbackOnOutcomes,
                )
            } ?: HealthCheckConfig()
            val d = ManagerConfig()
            val backend = r.str("backend")?.let { BackendPreference.parse(it) ?: run { errors += "backend must be auto, root or shizuku"; null } }
            return ManagerConfig(
                bots = bots,
                apiBase = r.str("api_base") ?: d.apiBase,
                backend = backend ?: d.backend,
                suPath = r.str("su_path")?.ifBlank { null },
                allowUntestedVersion = r.bool("allow_untested_version") ?: d.allowUntestedVersion,
                maxLevels = r.long("max_levels"),
                maxRunSecs = r.long("max_run_secs") ?: d.maxRunSecs,
                stallTimeoutSecs = r.long("stall_timeout_secs") ?: d.stallTimeoutSecs,
                scheduleIntervalMinutes = r.long("schedule_interval_minutes") ?: d.scheduleIntervalMinutes,
                pollIntervalSecs = r.long("poll_interval_secs") ?: d.pollIntervalSecs,
                syncBeforeRun = r.bool("sync_before_run") ?: d.syncBeforeRun,
                fixLoop = fl,
                healthCheck = hc,
            )
        }
    }
}
