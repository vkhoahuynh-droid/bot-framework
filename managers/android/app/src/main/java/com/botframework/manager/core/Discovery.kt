package com.botframework.manager.core

import java.io.ByteArrayOutputStream

/** A bot found in a repository the token can read. */
data class DiscoveredBot(val name: String, val repo: String, val channel: Channel, val version: String) {
    override fun toString(): String = "$name (${channel.id})"
}

/**
 * Outcome of [Discovery.discover]. `config` is the merged configuration (unchanged when nothing
 * new was found); `added` are the bots that were not configured before; `alreadyConfigured`
 * were found but kept exactly as the user set them up; `problems` are repos that publish a
 * `bot.json` this manager cannot use (non-bot repos are only counted in `nonBotRepos`).
 */
data class DiscoveryResult(
    val config: ManagerConfig,
    val added: List<DiscoveredBot>,
    val alreadyConfigured: List<DiscoveredBot>,
    val problems: List<String>,
    val nonBotRepos: Int,
) {
    /** One line for the UI and the log, e.g. `Discovered 1 bot: fillwords (beta)`. */
    fun summary(): String = buildString {
        append(
            when (added.size) {
                0 -> "No new bots found"
                1 -> "Discovered 1 bot: ${added[0]}"
                else -> "Discovered ${added.size} bots: ${added.joinToString()}"
            },
        )
        if (alreadyConfigured.isNotEmpty()) append("; already configured: ${alreadyConfigured.joinToString { it.name }}")
        if (problems.isNotEmpty()) append("; ${problems.size} repo(s) with an unusable bot.json")
    }
}

/**
 * Zero-JSON setup: finds bots in the repositories the saved token can read. A repository is a
 * bot when one of its published releases carries a valid schema-1 `bot.json` with an
 * `android-local` build. `stable` is chosen when a non-pre-release has one, otherwise `beta`.
 * New bots are appended to the config; bots that already exist (same name or same repo) keep
 * every user setting (channel, max_levels, target_level, enabled...).
 */
object Discovery {
    /**
     * Default for a newly discovered bot: a quick stall watchdog. The run-time limit is left unset so
     * the global `max_run_secs` applies; a short per-bot cap killed healthy multi-hour runs mid-level.
     */
    const val DEFAULT_STALL_TIMEOUT_SECS = 180L

    /**
     * Persistent-data flag per known bot. The contract has no manifest key for it, and passing
     * an unknown flag makes a bot exit `bad_args`, so unknown bots get none (set it in Advanced).
     */
    val KNOWN_PERSISTENT_DATA_DIR = mapOf("fillwords" to "--level-pack-dir")

    fun discover(
        config: ManagerConfig,
        repos: RepoLister,
        source: ReleaseSource,
        managerVersion: String,
        log: (String) -> Unit = {},
    ): DiscoveryResult {
        val listed = repos.listRepos()
        log("[discover] checking ${listed.size} repositories for bot releases")
        val bots = config.bots.toMutableList()
        val added = mutableListOf<DiscoveredBot>()
        val existing = mutableListOf<DiscoveredBot>()
        val problems = mutableListOf<String>()
        var nonBot = 0
        for (repo in listed) {
            val name = repo.fullName
            if (!ManagerConfig.isRepo(name) || repo.archived) {
                nonBot++; continue
            }
            val found = try {
                inspect(name, source, managerVersion)
            } catch (e: ManagerException) {
                problems += "$name: ${e.text}"
                log("[discover] $name: ${e.text}")
                continue
            }
            if (found == null) {
                nonBot++; continue
            }
            val same = bots.firstOrNull { it.name == found.name || it.repo.equals(name, ignoreCase = true) }
            if (same != null) {
                existing += found
                log("[discover] $name: ${found.name} is already configured; settings kept")
                continue
            }
            bots += BotConfig(
                name = found.name,
                repo = name,
                channel = found.channel,
                enabled = true,
                source = "release",
                stallTimeoutSecs = DEFAULT_STALL_TIMEOUT_SECS,
                persistentDataDir = KNOWN_PERSISTENT_DATA_DIR[found.name],
            )
            added += found
            log("[discover] $name: found ${found.name} ${found.version} on ${found.channel.id}")
        }
        val merged = if (added.isEmpty()) config else config.copy(bots = bots)
        val errors = merged.validate()
        if (errors.isNotEmpty()) fail("discovered bots do not form a valid config: ${errors.joinToString("; ")}")
        return DiscoveryResult(merged, added, existing, problems, nonBot)
    }

    /**
     * The bot published in `repo`, or null when it publishes no `bot.json`. A `bot.json` that
     * this manager cannot use (bad JSON, wrong schema, no `android-local` build) is an error.
     */
    fun inspect(repo: String, source: ReleaseSource, managerVersion: String): DiscoveredBot? {
        val releases = source.listReleases(repo)
        val (channel, release) = Releases.select(releases, Channel.STABLE)?.let { Channel.STABLE to it }
            ?: Releases.select(releases, Channel.BETA)?.let { Channel.BETA to it }
            ?: return null
        val asset = release.asset(Manifest.MANIFEST_FILE) ?: return null
        val buf = ByteArrayOutputStream()
        source.download(repo, asset, buf, Store.MAX_MANIFEST_BYTES)
        val manifest = Manifest.parse(buf.toByteArray())
        val errors = manifest.validate(managerVersion)
        if (errors.isNotEmpty()) fail("${release.tagName}: ${errors.joinToString("; ")}")
        return DiscoveredBot(manifest.name, repo, channel, manifest.version)
    }
}
