package com.botframework.manager.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.net.InetSocketAddress
import java.util.Collections

class BackendTest {
    @Test
    fun rootProbeTriesTheConfiguredSuFirstThenTheStandardOrder() {
        val tried = mutableListOf<String>()
        val su = RootProbe.probe("/data/adb/ksu/bin/su") { c -> tried += c; if (c == "/system/xbin/mu_bak") "uid check\n0\n" else "2000" }
        assertEquals("/system/xbin/mu_bak", su)
        assertEquals(listOf("/data/adb/ksu/bin/su", "su", "/system/xbin/mu_bak"), tried)
        assertEquals(listOf("su", "/system/xbin/mu_bak", "/system/xbin/su", "/sbin/su"), RootProbe.candidates("su"))
        assertNull(RootProbe.probe(null) { null })
    }

    @Test
    fun shellChoiceAvoidsNestedSuAndRespectsDeclaredShells() {
        assertEquals(ShellChoice.Direct, ShellChoice.choose(BackendKind.ROOT, listOf("su", "shizuku", "direct"), "su"))
        assertEquals(ShellChoice.Su("/system/xbin/mu_bak"), ShellChoice.choose(BackendKind.ROOT, listOf("su", "shizuku"), "/system/xbin/mu_bak"))
        assertEquals(ShellChoice.Shizuku(RemoteLayout.RISH_SHIM), ShellChoice.choose(BackendKind.ROOT, listOf("shizuku"), "su"))
        assertEquals(ShellChoice.Direct, ShellChoice.choose(BackendKind.SHIZUKU, listOf("direct", "su"), null))
        assertEquals(ShellChoice.Shizuku(RemoteLayout.RISH_SHIM), ShellChoice.choose(BackendKind.SHIZUKU, listOf("su", "shizuku"), null))
        assertNull(ShellChoice.choose(BackendKind.SHIZUKU, listOf("su"), null))
        assertEquals(listOf("--shell", "su", "--su", "/sbin/su"), ShellChoice.Su("/sbin/su").args)
    }

    private fun manifest(root: String = "optional", shells: List<String> = listOf("su", "shizuku")) =
        Manifest.parse(Releases4Test.files("fillwords", "1.0.0", shells = shells, root = root)[0].second)

    @Test
    fun gatesFollowTheContract() {
        val m = manifest()
        val arm = listOf("arm64-v8a", "armeabi-v7a")
        assertEquals(Gate.Run(false, ShellChoice.Su("su")), Gates.check(m, BackendKind.ROOT, "su", 300871, false, arm))
        assertEquals(Gate.Run(false, ShellChoice.Shizuku(RemoteLayout.RISH_SHIM)), Gates.check(m, BackendKind.SHIZUKU, null, 300871, false, arm))
        val req = Gates.check(manifest(root = "required"), BackendKind.SHIZUKU, null, 300871, false, arm)
        assertTrue(req is Gate.Skip && req.reason.contains("requires root"))
        assertTrue(Gates.check(manifest(root = "required"), BackendKind.ROOT, "su", 300871, false, arm) is Gate.Run)
        assertTrue((Gates.check(m, null, null, 300871, false, arm) as Gate.Skip).reason.contains("no root and no Shizuku"))
        assertTrue((Gates.check(m, BackendKind.ROOT, "su", null, false, arm) as Gate.Skip).reason.contains("not installed"))
        assertTrue((Gates.check(m, BackendKind.ROOT, "su", 300872, false, arm) as Gate.Skip).reason.contains("300872"))
        assertEquals(Gate.Run(true, ShellChoice.Su("su")), Gates.check(m, BackendKind.ROOT, "su", 300872, true, arm))
        assertTrue((Gates.check(m, BackendKind.ROOT, "su", 300871, false, listOf("x86_64")) as Gate.Skip).reason.contains("aarch64"))
        assertTrue((Gates.check(manifest(shells = listOf("su")), BackendKind.SHIZUKU, null, 300871, false, arm) as Gate.Skip).reason.contains("none of which"))
    }

    @Test
    fun procTreeKillsChildrenFirst() {
        val ps = """
              PID  PPID
                1     0
              500     1
              600   500
              601   500
              700   600
              900     1
            junk line
        """.trimIndent()
        assertEquals(listOf(700, 600, 601, 500), ProcTree.descendants(ps, 500))
        assertEquals(listOf(42), ProcTree.descendants(ps, 42))
    }

    @Test
    fun launchScriptQuotesEverythingAndRecordsItsPid() {
        val s = LaunchSpec("/data/local/tmp/bot-manager/runs/fillwords/r1", "/data/local/tmp/bot-manager/fillwords/1.0.0/fillwords-1.0.0-android-aarch64",
            listOf("--max-levels", "5", "--seed", "it's; rm -rf /")).script()
        assertTrue(s, s.contains("echo \$\$ > /data/local/tmp/bot-manager/runs/fillwords/r1/.bot.pid"))
        assertTrue(s, s.contains("exec /data/local/tmp/bot-manager/fillwords/1.0.0/fillwords-1.0.0-android-aarch64 --max-levels 5 --seed 'it'\\''s; rm -rf /'"))
        assertEquals("'a b'", Sh.quote("a b"))
        assertEquals("''", Sh.quote(""))
        assertEquals("'\$(x)'", Sh.quote("\$(x)"))
    }

    @Test
    fun shellDeviceStagesVerifiesListsAndKills() {
        val sh = RecordingShell(rules = listOf(
            "sha256sum" to ok("${"ab".repeat(32)}  /data/local/tmp/bot-manager/x\n"),
            "for f in" to ok("12 report.json\n5 unknown/1_unknown_screen.png\n3 ../../etc/passwd\n4 unknown/../x\n7 a/b/c\n9 last stuck.png\n"),
            "ps -A" to ok("4321\n---\n  PID  PPID\n4321 1\n4400 4321\n"),
        ))
        val d = ShellDevice(sh)
        assertEquals("ab".repeat(32), d.sha256("/data/local/tmp/bot-manager/x"))
        d.writeFile("/data/local/tmp/bot-manager/f/1.0.0/bin", "elf".byteInputStream(), executable = true)
        assertEquals("cat > /data/local/tmp/bot-manager/f/1.0.0/bin.tmp && chmod 0755 /data/local/tmp/bot-manager/f/1.0.0/bin.tmp && mv -f /data/local/tmp/bot-manager/f/1.0.0/bin.tmp /data/local/tmp/bot-manager/f/1.0.0/bin", sh.commands.last())
        assertEquals("elf", String(sh.stdins.last()!!))
        assertEquals(listOf("report.json" to 12L, "unknown/1_unknown_screen.png" to 5L, "last stuck.png" to 9L), d.list("/data/local/tmp/bot-manager/runs/f/r1"))
        val p = d.start(LaunchSpec("/data/local/tmp/bot-manager/runs/f/r1", "/bin/bot", listOf("--x")))
        // Root: global mount namespace (KernelSU "Inherited" would hide the game's /data/data).
        assertEquals(
            "spawn:if nsenter -t 1 -m -- true 2>/dev/null; then exec nsenter -t 1 -m -- sh /data/local/tmp/bot-manager/runs/f/r1/.launch.sh; else exec sh /data/local/tmp/bot-manager/runs/f/r1/.launch.sh; fi",
            sh.commands.last(),
        )
        assertEquals("sh /x/.launch.sh", ShellDevice.launchCommand(BackendKind.SHIZUKU, "/x/.launch.sh"))
        p.killTree()
        assertEquals("kill -9 4400 4321 2>/dev/null; exit 0", sh.commands.last())
        d.fixOwnership()
        assertEquals("chown -R 2000:2000 /data/local/tmp/bot-manager", sh.commands.last())
        try {
            d.removeTree("/data/data/com.example"); org.junit.Assert.fail()
        } catch (_: IllegalArgumentException) {
        }
        val missing = ShellDevice(RecordingShell(rules = listOf("sha256sum" to ExecResult(1, ByteArray(0), ""))))
        assertNull(missing.sha256("/data/local/tmp/bot-manager/none"))
        val shizuku = RecordingShell(BackendKind.SHIZUKU)
        ShellDevice(shizuku).fixOwnership()
        assertTrue("no chown without root", shizuku.commands.isEmpty())
    }

    @Test
    fun botArgsFollowTheRunProtocol() {
        val a = BotArgs.build(ShellChoice.Direct, "inject", "/r", 5, true, listOf("--injector-jar" to "/s/j.jar"), "--level-pack-dir" to "/p", listOf("--seed", "7"))
        assertEquals(listOf(
            "--platform", "android-local", "--device", "local", "--shell", "direct", "--input-mode", "inject", "--artifacts", "/r",
            "--report", "/r/report.json", "--max-levels", "5", "--allow-untested-version", "--injector-jar", "/s/j.jar",
            "--level-pack-dir", "/p", "--seed", "7",
        ), a)
        val b = BotArgs.build(ShellChoice.Su("/system/xbin/mu_bak"), null, "/r", null, false, emptyList(), null, emptyList())
        assertFalse(b.contains("--allow-untested-version") || b.contains("--max-levels") || b.contains("--input-mode"))
        assertFalse(b.contains("--target-level"))
        assertEquals("/system/xbin/mu_bak", b[b.indexOf("--su") + 1])
    }

    @Test
    fun targetLevelIsPassedOnlyWhenSet() {
        fun args(target: Long?) = BotArgs.build(ShellChoice.Direct, null, "/r", 5, false, emptyList(), null, emptyList(), targetLevel = target)
        val a = args(331)
        assertEquals("331", a[a.indexOf("--target-level") + 1])
        assertEquals("--target-level comes right after --max-levels", a.indexOf("--max-levels") + 2, a.indexOf("--target-level"))
        assertFalse(args(0).contains("--target-level"))
        assertFalse(args(null).contains("--target-level"))
        assertTrue("--target-level" in Manifest.MANAGER_FLAGS)
    }
}

