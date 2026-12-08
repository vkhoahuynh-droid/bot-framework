package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class JsonTest {
    @Test
    fun roundTripsAndMatchesSerdeCompactOutput() {
        val v = Json.parse("""{"a":[1,-2,3.5,true,null,"x\"\\\n\u0001é"],"b":{},"c":[]}""")
        assertEquals("""{"a":[1,-2,3.5,true,null,"x\"\\\n\u0001é"],"b":{},"c":[]}""", Json.stringify(v))
        assertEquals("{\n  \"k\": [\n    1,\n    2\n  ],\n  \"e\": {}\n}", Json.pretty(linkedMapOf("k" to listOf(1, 2), "e" to emptyMap<String, Any>())))
        assertEquals(9007199254740993L, Json.parse("9007199254740993"))
        assertEquals("😀", Json.parse("\"\\ud83d\\ude00\""))
        for (bad in listOf("{", "[1,]", "{\"a\" 1}", "tru", "\"\u0001\"", "1 2", "{\"a\":1,}")) {
            try {
                Json.parse(bad); fail(bad)
            } catch (_: Json.ParseException) {
            }
        }
    }
}

class ManifestTest {
    private fun sample(): Manifest = Manifest.parse(
        """{
          "schema": 1, "name": "fillwords", "version": "0.2.0-beta.1", "protocol": 1,
          "minManagerVersion": "0.1.0", "package": "com.openmygame.games.android.fillwordsoffline",
          "versionCodes": [300871], "root": "optional", "futureKey": true,
          "platforms": {
            "windows-adb": {"file": "fillwords-0.2.0-beta.1-windows-x86_64.exe",
              "sha256": "d6fa890b24cf5bcfbe87a83fcf898a0ae6a4fd38481fc5b57138e780981e4516", "size": 4539904, "arch": "x86_64"},
            "android-local": {"file": "fillwords-0.2.0-beta.1-android-aarch64",
              "sha256": "22b943d127b7b41a8abae568e088d3faa73b822d5cc84439059c0b1f13ba5f02", "size": 7, "arch": "aarch64", "shells": ["su", "shizuku"]}
          },
          "assets": [{"name": "injector", "file": "fillwords-inject-0.2.0-beta.1.jar",
            "sha256": "545f2fbca1bd07b3e5381cf570275cb4127ee9622b5a8eac1b476abce0e0799d", "size": 6200,
            "platforms": ["windows-adb", "android-local"], "arg": "--injector-jar"}]
        }""".toByteArray(),
    )

    @Test
    fun realFillwordsManifestIsValidAndListsAndroidFiles() {
        val m = sample()
        assertEquals(emptyList<String>(), m.validate("0.1.0"))
        val files = m.localFiles()
        assertEquals(2, files.size)
        assertNull(files[0].arg)
        assertEquals("fillwords-0.2.0-beta.1-android-aarch64", files[0].file)
        assertEquals("--injector-jar", files[1].arg)
        assertEquals(listOf("su", "shizuku"), m.local!!.shells)
        assertTrue(!m.rootRequired && m.supportsVersionCode(300871) && !m.supportsVersionCode(300872))
    }

    private fun rejects(expected: String, edit: (Manifest) -> Manifest) {
        val errors = edit(sample()).validate("0.1.0")
        assertTrue("$expected not in $errors", errors.any { it.contains(expected) })
    }

    private fun Manifest.local(f: (PlatformFile) -> PlatformFile) = copy(platforms = platforms + (Manifest.PLATFORM to f(platforms.getValue(Manifest.PLATFORM))))
    private fun Manifest.asset(f: (AssetFile) -> AssetFile) = copy(assets = listOf(f(assets[0])))

    @Test
    fun rejectsContractAndManagerGateViolations() {
        rejects("schema 2 is not supported") { it.copy(schema = 2) }
        rejects("protocol 2") { it.copy(protocol = 2) }
        rejects("needs manager 0.2.0") { it.copy(minManagerVersion = "0.2.0") }
        rejects("minManagerVersion") { it.copy(minManagerVersion = "latest") }
        rejects("not SemVer") { it.copy(version = "1.0") }
        rejects("name") { it.copy(name = "Fill Words") }
        rejects("package") { it.copy(packageName = "fillwords") }
        rejects("versionCodes") { it.copy(versionCodes = listOf(2, 1)) }
        rejects("versionCodes") { it.copy(versionCodes = emptyList()) }
        rejects("root") { it.copy(root = "maybe") }
        rejects("no android-local build") { it.copy(platforms = it.platforms - Manifest.PLATFORM) }
        for (bad in listOf("../evil", "dir\\evil", "C:evil", "a/b", " lead")) {
            rejects("bare file name") { m -> m.local { it.copy(file = bad) } }
            rejects("bare file name") { m -> m.asset { it.copy(file = bad) } }
        }
        rejects("sha256") { m -> m.local { it.copy(sha256 = "A".repeat(64)) } }
        rejects("sha256") { m -> m.local { it.copy(sha256 = "a".repeat(63)) } }
        rejects("size") { m -> m.local { it.copy(size = 0) } }
        rejects("shells must list") { m -> m.local { it.copy(shells = emptyList()) } }
        rejects("unknown shell") { m -> m.local { it.copy(shells = listOf("adb")) } }
        rejects("arch") { m -> m.local { it.copy(arch = "armv7") } }
        rejects("arg") { m -> m.asset { it.copy(arg = "--shell") } }
        rejects("arg") { m -> m.asset { it.copy(arg = "injector-jar") } }
        rejects("reserved") { m -> m.asset { it.copy(file = "bot.json") } }
        rejects("unique") { m -> m.asset { it.copy(file = m.platforms.getValue(Manifest.PLATFORM).file) } }
    }

    @Test
    fun assetsForOtherPlatformsAreIgnoredAndTypesAreChecked() {
        val m = sample().let { s -> s.copy(assets = listOf(s.assets[0].copy(platforms = listOf("windows-adb"), arg = "--device"))) }
        assertEquals(emptyList<String>(), m.validate("0.1.0"))
        assertEquals(1, m.localFiles().size)
        for (bad in listOf("""{"schema":"1"}""", """[]""", """{"schema":1,"name":"x","version":"1.0.0","protocol":1,"minManagerVersion":"0.1.0","package":"a.b","versionCodes":["1"],"root":"optional","platforms":{}}""")) {
            try {
                Manifest.parse(bad.toByteArray()); fail(bad)
            } catch (e: ManagerException) {
                assertTrue(e.text, e.text.contains("not a valid manifest"))
            }
        }
    }

    @Test
    fun semverPrecedence() {
        fun v(s: String) = SemVer.parse(s)!!
        assertTrue(v("1.0.0-alpha") < v("1.0.0-alpha.1"))
        assertTrue(v("1.0.0-alpha.1") < v("1.0.0-alpha.beta"))
        assertTrue(v("1.0.0-beta.2") < v("1.0.0-beta.11"))
        assertTrue(v("1.0.0-rc.1") < v("1.0.0"))
        assertTrue(v("0.2.0") > v("0.1.9"))
        assertEquals(v("1.0.0+build.1"), v("1.0.0"))
        for (bad in listOf("1.0", "01.0.0", "1.0.0-", "1.0.0-01", "v1.0.0", "1.0.0.0")) assertNull(bad, SemVer.parse(bad))
    }
}

class ReleaseSelectionTest {
    private fun rel(tag: String, pre: Boolean, date: String, draft: Boolean = false, manifest: Boolean = true) =
        Release(tag.hashCode().toLong(), tag, draft, pre, date, if (manifest) listOf(ReleaseAsset(1, "bot.json", 10)) else emptyList())

    @Test
    fun channelComesFromThePrereleaseFlagNotTheVersionString() {
        val list = listOf(
            rel("v2.0.0", pre = true, date = "2026-12-05"), // plain version, flagged pre-release: beta only
            rel("v1.9.0-beta.3", pre = false, date = "2026-12-04"), // beta-looking tag, published as stable
            rel("v3.0.0", pre = false, date = "2026-12-06", draft = true), // drafts never count
            rel("v2.5.0", pre = false, date = "2026-12-07", manifest = false), // no bot.json
            rel("v1.0.0", pre = false, date = "2026-12-01"),
        )
        assertEquals("v1.9.0-beta.3", Releases.select(list, Channel.STABLE)?.tagName)
        assertEquals("v2.0.0", Releases.select(list, Channel.BETA)?.tagName)
        assertNull(Releases.select(emptyList(), Channel.BETA))
        // A strictly later publish date wins over list order.
        assertEquals("v1.1.0", Releases.select(listOf(rel("v1.0.0", false, "2026-12-01"), rel("v1.1.0", false, "2026-12-02")), Channel.STABLE)?.tagName)
    }

    @Test
    fun queryAndUploadHelpers() {
        assertEquals("bot-failure", GitHubClient.queryValue("bot-failure"))
        assertEquals("a%20b%2Cc%2F%C3%A9", GitHubClient.queryValue("a b,c/é"))
        assertEquals("https://uploads.github.com", GitHubClient.uploadBase("https://api.github.com/"))
        assertEquals("https://ghe.example/api/uploads", GitHubClient.uploadBase("https://ghe.example/api/v3"))
        assertEquals("http://127.0.0.1:9", GitHubClient.uploadBase("http://127.0.0.1:9"))
        assertTrue(!GitHubClient("https://api.github.com", TOKEN).toString().contains(TOKEN))
    }
}

class ConfigTest {
    @Test
    fun parsesDefaultsRoundTripsAndRefusesTypos() {
        val cfg = ManagerConfig.parse("""{"bots":[{"name":"fillwords","repo":"vkhoahuynh-droid/fillwords","channel":"beta","persistent_data_dir":"--level-pack-dir"}],"su_path":"/system/xbin/mu_bak"}""")
        assertEquals(Channel.BETA, cfg.bots[0].channel)
        assertEquals(BackendPreference.AUTO, cfg.backend)
        assertEquals(10_485_760L, cfg.fixLoop.maxBundleBytes)
        assertEquals(1L to 2L, cfg.healthCheck.minSuccessRuns to cfg.healthCheck.maxFailuresBeforeRollback)
        assertEquals(cfg, ManagerConfig.parse(cfg.toJsonText()))
        fun bad(json: String, expected: String) = try {
            ManagerConfig.parse(json); fail(json)
        } catch (e: ManagerException) {
            assertTrue("${e.text} lacks $expected", e.text.contains(expected))
        }
        bad("""{"botz":[]}""", "unknown key \"botz\"")
        bad("""{"bots":[{"name":"a","repo":"o/a","chanel":"beta"}]}""", "unknown key \"chanel\"")
        bad("""{"bots":[{"name":"a","repo":"nope"}]}""", "owner/repo")
        bad("""{"bots":[{"name":"a","repo":"o/a","extra_args":["--device=x"]}]}""", "may not set --device")
        bad("""{"bots":[{"name":"a","repo":"o/a"},{"name":"a","repo":"o/a"}]}""", "duplicate")
        bad("""{"su_path":"su; rm -rf /"}""", "su_path")
        bad("""{"fix_loop":{"max_bundle_bytes":10}}""", "max_bundle_bytes")
        bad("""{"health_check":{"min_success_runs":0}}""", "min_success_runs")
        bad("""{"health_check":{"rollback_on_outcomes":["ok"]}}""", "rollback_on_outcomes")
        bad("""{"backend":"magic"}""", "backend")
    }

    @Test
    fun syncBeforeRunDefaultsTrueParsesAndRoundTrips() {
        assertTrue(ManagerConfig().syncBeforeRun)
        assertTrue(ManagerConfig.parse("{}").syncBeforeRun)
        assertTrue(ManagerConfig().toJsonText().contains("\"sync_before_run\": true"))
        val off = ManagerConfig.parse("""{"sync_before_run":false}""")
        assertFalse(off.syncBeforeRun)
        assertTrue(off.toJsonText().contains("\"sync_before_run\": false"))
        assertEquals(off, ManagerConfig.parse(off.toJsonText()))
        assertEquals(ManagerConfig(), ManagerConfig.parse(ManagerConfig().toJsonText()))
        try {
            ManagerConfig.parse("""{"sync_before_run":"yes"}"""); fail("string accepted")
        } catch (e: ManagerException) {
            assertTrue(e.text, e.text.contains("sync_before_run must be true or false"))
        }
    }

    @Test
    fun targetLevelParsesRoundTripsAndIsValidated() {
        val cfg = ManagerConfig.parse("""{"bots":[{"name":"fillwords","repo":"o/fillwords","target_level":331}]}""")
        assertEquals(331L, cfg.bots[0].targetLevel)
        assertTrue(cfg.toJsonText().contains("\"target_level\": 331"))
        assertEquals(cfg, ManagerConfig.parse(cfg.toJsonText()))
        assertNull(ManagerConfig.parse("""{"bots":[{"name":"a","repo":"o/a"}]}""").bots[0].targetLevel)
        assertFalse("unset target is not written", ManagerConfig(bots = listOf(BotConfig("a", "o/a"))).toJsonText().contains("target_level"))
        fun bad(json: String, expected: String) = try {
            ManagerConfig.parse(json); fail(json)
        } catch (e: ManagerException) {
            assertTrue("${e.text} lacks $expected", e.text.contains(expected))
        }
        bad("""{"bots":[{"name":"a","repo":"o/a","target_level":-1}]}""", "target_level must be between 0 and 4294967295")
        bad("""{"bots":[{"name":"a","repo":"o/a","target_level":4294967296}]}""", "target_level must be between")
        bad("""{"bots":[{"name":"a","repo":"o/a","target_level":"331"}]}""", "target_level must be an integer")
        bad("""{"bots":[{"name":"a","repo":"o/a","extra_args":["--target-level=5"]}]}""", "may not set --target-level")
    }
}
