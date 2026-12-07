package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.OutputStream

/** Releases per repository (FakeSource answers every repo with the same list). */
private class RepoSources(val byRepo: Map<String, FakeSource>) : ReleaseSource {
    val listed = mutableListOf<String>()
    override fun listReleases(repo: String): List<Release> {
        listed += repo
        return byRepo[repo]?.listReleases(repo) ?: throw ManagerException("list releases of $repo: not found (404)")
    }
    override fun download(repo: String, asset: ReleaseAsset, out: OutputStream, maxBytes: Long): Long =
        byRepo.getValue(repo).download(repo, asset, out, maxBytes)
}

class DiscoveryTest {
    private fun source(vararg releases: Triple<String, Boolean, String>, name: String = "fillwords"): FakeSource {
        val s = FakeSource()
        // Oldest first: FakeSource keeps GitHub's newest-first order.
        for ((version, pre, published) in releases) Releases4Test.publish(s, name, version, pre, published)
        return s
    }

    private fun lister(vararg names: String) = RepoLister { names.map { RepoInfo(it) } }

    @Test
    fun stableRepoIsAddedOnStableWithDefaults() {
        val src = RepoSources(mapOf(
            "me/fillwords" to source(
                Triple("1.0.0", false, "2026-12-01T00:00:00Z"),
                Triple("1.1.0-beta.1", true, "2026-12-02T00:00:00Z"),
            ),
        ))
        val r = Discovery.discover(ManagerConfig(), lister("me/fillwords"), src, MANAGER_VERSION)
        val bot = r.config.bots.single()
        assertEquals(BotConfig(
            name = "fillwords", repo = "me/fillwords", channel = Channel.STABLE, enabled = true, source = "release",
            maxRunSecs = 1_800, stallTimeoutSecs = 180, persistentDataDir = "--level-pack-dir",
        ), bot)
        assertEquals(listOf(DiscoveredBot("fillwords", "me/fillwords", Channel.STABLE, "1.0.0")), r.added)
        assertEquals("Discovered 1 bot: fillwords (stable)", r.summary())
        // The merged config is valid and round-trips.
        assertEquals(r.config, ManagerConfig.parse(r.config.toJsonText()))
    }

    @Test
    fun betaOnlyRepoIsAddedOnBeta() {
        val src = RepoSources(mapOf("me/fillwords" to source(Triple("0.2.0-beta.1", true, "2026-12-05T00:00:00Z"))))
        val r = Discovery.discover(ManagerConfig(), lister("me/fillwords"), src, MANAGER_VERSION)
        assertEquals(Channel.BETA, r.config.bots.single().channel)
        assertEquals("Discovered 1 bot: fillwords (beta)", r.summary())
    }

    @Test
    fun nonBotReposAreSkippedCleanly() {
        val framework = FakeSource().apply {
            // A release without bot.json, a draft with one: neither makes a bot.
            add("v1.0.0", false, "2026-12-01T00:00:00Z", listOf("notes.txt" to "x".toByteArray()))
            add("v9", false, "2026-12-03T00:00:00Z", Releases4Test.files("framework", "9.0.0"), draft = true)
        }
        val src = RepoSources(mapOf(
            "me/bot-framework" to framework,
            "me/empty" to FakeSource(),
            "me/fillwords" to source(Triple("0.2.0-beta.1", true, "2026-12-05T00:00:00Z")),
        ))
        val repos = RepoLister { listOf(RepoInfo("me/bot-framework"), RepoInfo("me/empty"), RepoInfo("me/old", archived = true), RepoInfo("me/fillwords")) }
        val r = Discovery.discover(ManagerConfig(), repos, src, MANAGER_VERSION)
        assertEquals(listOf("fillwords"), r.config.bots.map { it.name })
        assertEquals(3, r.nonBotRepos)
        assertTrue(r.problems.isEmpty())
        assertTrue("archived repos are not even listed", "me/old" !in src.listed)
    }

    @Test
    fun existingBotsKeepEverySetting() {
        val mine = BotConfig(
            name = "fillwords", repo = "me/fillwords", channel = Channel.BETA, enabled = false,
            maxLevels = 7, targetLevel = 331, inputMode = "inject", maxRunSecs = 9_000, stallTimeoutSecs = 400,
            persistentDataDir = "--level-pack-dir", extraArgs = listOf("--seed", "7"),
        )
        val cfg = ManagerConfig(bots = listOf(mine), maxLevels = 3)
        val src = RepoSources(mapOf(
            // Stable exists now, but the user picked beta: discovery must not switch it.
            "me/fillwords" to source(Triple("1.0.0", false, "2026-12-06T00:00:00Z")),
            "me/wordle" to source(Triple("0.1.0", false, "2026-12-06T00:00:00Z"), name = "wordle"),
        ))
        val r = Discovery.discover(cfg, lister("me/fillwords", "me/wordle"), src, MANAGER_VERSION)
        assertEquals(mine, r.config.bot("fillwords"))
        assertEquals(3L, r.config.maxLevels)
        assertEquals(listOf("fillwords", "wordle"), r.config.bots.map { it.name })
        // Unknown bots get no persistent-data flag (an unknown flag would make them exit bad_args).
        assertNull(r.config.bot("wordle")?.persistentDataDir)
        assertEquals(listOf("fillwords"), r.alreadyConfigured.map { it.name })
        assertEquals("Discovered 1 bot: wordle (stable); already configured: fillwords", r.summary())

        // Nothing new: the very same config comes back.
        val again = Discovery.discover(r.config, lister("me/fillwords", "me/wordle"), src, MANAGER_VERSION)
        assertSame(r.config, again.config)
        assertEquals("No new bots found; already configured: fillwords, wordle", again.summary())
    }

    @Test
    fun unusableManifestsAndUnreachableReposAreReportedNotFatal() {
        val bad = source(Triple("1.0.0", false, "2026-12-01T00:00:00Z"), name = "badbot").apply {
            setBlob("v1.0.0", "bot.json", """{"schema":2}""".toByteArray())
        }
        val src = RepoSources(mapOf(
            "me/badbot" to bad,
            "me/fillwords" to source(Triple("1.0.0", false, "2026-12-01T00:00:00Z")),
        ))
        val r = Discovery.discover(ManagerConfig(), lister("me/badbot", "me/gone", "me/fillwords"), src, MANAGER_VERSION)
        assertEquals(listOf("fillwords"), r.config.bots.map { it.name })
        assertEquals(2, r.problems.size)
        assertTrue(r.problems.toString(), r.problems.any { it.startsWith("me/badbot:") } && r.problems.any { it.startsWith("me/gone:") })
    }

    @Test
    fun managerDiscoverBotsNeedsAToken() {
        val dir = tempDir("disc")
        val m = Manager(dir, ManagerConfig(), FakeSource(), null, emptyList(), { _, _ -> null }, FakeDevice())
        try {
            m.discoverBots(); fail()
        } catch (e: ManagerException) {
            assertTrue(e.text, e.text.contains("GitHub token"))
        }
        val src = RepoSources(mapOf("me/fillwords" to source(Triple("0.2.0-beta.1", true, "2026-12-05T00:00:00Z"))))
        val logs = mutableListOf<String>()
        val withRepos = Manager(dir, ManagerConfig(), src, null, emptyList(), { _, _ -> null }, FakeDevice(), log = { logs += it }, repos = lister("me/fillwords"))
        assertEquals("fillwords", withRepos.discoverBots().added.single().name)
        assertTrue(logs.toString(), logs.any { it == "[discover] Discovered 1 bot: fillwords (beta)" })
    }
}
