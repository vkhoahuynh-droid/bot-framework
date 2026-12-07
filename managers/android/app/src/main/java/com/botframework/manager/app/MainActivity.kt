package com.botframework.manager.app

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import com.botframework.manager.backend.ShizukuShell
import com.botframework.manager.backend.ShizukuState
import com.botframework.manager.core.BackendPreference
import com.botframework.manager.core.BotConfig
import com.botframework.manager.core.Channel
import com.botframework.manager.core.Health
import com.botframework.manager.core.MANAGER_VERSION
import com.botframework.manager.core.ManagerConfig
import com.botframework.manager.core.Store
import com.botframework.manager.core.Triage
import rikka.shizuku.Shizuku

/**
 * Single activity with three tabs: Dashboard (backend status, bots, actions), Logs & Runs (live
 * stdout events and run history with issue links) and Settings (token, bots, fix loop, runner).
 * All work is sent to [BotService]; the UI only reads state.
 */
class MainActivity : Activity() {
    private lateinit var host: Host
    private lateinit var content: LinearLayout
    private lateinit var scroll: ScrollView
    private var tab = Tab.DASHBOARD
    private val ui = Handler(Looper.getMainLooper())
    private var refreshQueued = false
    private val tabButtons = mutableMapOf<Tab, Button>()

    private enum class Tab(val title: String) { DASHBOARD("Dashboard"), LOGS("Logs & Runs"), SETTINGS("Settings") }

    private val onChange: () -> Unit = {
        if (!refreshQueued) {
            refreshQueued = true
            ui.postDelayed({
                refreshQueued = false
                if (tab != Tab.SETTINGS) render()
            }, 500)
        }
    }

    private val permissionListener = Shizuku.OnRequestPermissionResultListener { code, result ->
        if (code == ShizukuShell.PERMISSION_REQUEST) {
            toast(if (result == PackageManager.PERMISSION_GRANTED) "Shizuku permission granted" else "Shizuku permission denied")
            ui.post { render() }
        }
    }
    private val binderListener = Shizuku.OnBinderReceivedListener { ui.post { if (tab == Tab.DASHBOARD) render() } }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        host = Host.get(this@MainActivity)
        val root = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.VERTICAL }
        val bar = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.HORIZONTAL; setPadding(dp(8), dp(8), dp(8), 0) }
        for (t in Tab.entries) {
            val b = Button(this@MainActivity).apply {
                text = t.title
                isAllCaps = false
                setOnClickListener { tab = t; render() }
            }
            tabButtons[t] = b
            bar.addView(b, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        }
        root.addView(bar)
        scroll = ScrollView(this@MainActivity)
        content = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.VERTICAL; setPadding(dp(12), dp(8), dp(12), dp(24)) }
        scroll.addView(content)
        root.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        setContentView(root)
        runCatching {
            Shizuku.addRequestPermissionResultListener(permissionListener)
            Shizuku.addBinderReceivedListenerSticky(binderListener)
        }
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        render()
    }

    override fun onResume() {
        super.onResume()
        host.addListener(onChange)
        if (tab != Tab.SETTINGS) render()
    }

    override fun onPause() {
        host.removeListener(onChange)
        super.onPause()
    }

    override fun onDestroy() {
        runCatching {
            Shizuku.removeRequestPermissionResultListener(permissionListener)
            Shizuku.removeBinderReceivedListener(binderListener)
        }
        super.onDestroy()
    }

    private fun render() {
        for ((t, b) in tabButtons) b.isEnabled = t != tab
        content.removeAllViews()
        when (tab) {
            Tab.DASHBOARD -> dashboard()
            Tab.LOGS -> logs()
            Tab.SETTINGS -> settings()
        }
    }

    // ---- Dashboard -------------------------------------------------------------------------

    private fun dashboard() {
        val cfg = host.config()
        card {
            heading("Bot Manager $MANAGER_VERSION")
            val rootText = when {
                !host.rootProbed -> "not checked yet"
                host.lastRootProbe != null -> "available (${host.lastRootProbe})"
                else -> "not available"
            }
            badgeLine("Root (su)", rootText, if (host.lastRootProbe != null) GOOD else if (host.rootProbed) BAD else NEUTRAL)
            val sz = ShizukuShell.state()
            badgeLine("Shizuku", when (sz) {
                ShizukuState.READY -> "running, permission granted"
                ShizukuState.NO_PERMISSION -> "running, permission needed"
                ShizukuState.TOO_OLD -> "too old (needs v11+)"
                ShizukuState.NOT_RUNNING -> "not running"
            }, when (sz) {
                ShizukuState.READY -> GOOD
                ShizukuState.NO_PERMISSION -> WARN
                else -> NEUTRAL
            })
            label("Backend preference: ${cfg.backend.id}" + (cfg.suPath?.let { ", su override $it" } ?: ""))
            row(
                button("Check root & Shizuku") { BotService.task(this@MainActivity, BotService.TASK_PROBE) },
                if (sz == ShizukuState.NO_PERMISSION) button("Grant Shizuku permission") {
                    runCatching { Shizuku.requestPermission(ShizukuShell.PERMISSION_REQUEST) }.onFailure { toast("Shizuku: ${it.message}") }
                } else null,
            )
        }
        card {
            heading("Runner")
            badgeLine("Status", host.status, if (host.busy) WARN else NEUTRAL)
            badgeLine(
                "Scheduler", if (host.scheduleEnabled) "on, every ${cfg.scheduleIntervalMinutes} min (release poll every ${cfg.pollIntervalSecs / 60} min)" else "off",
                if (host.scheduleEnabled) GOOD else NEUTRAL,
            )
            row(
                button("Sync all") { BotService.task(this@MainActivity, BotService.TASK_SYNC) },
                button("Run all now") { BotService.task(this@MainActivity, BotService.TASK_RUN) },
                button("Stop") { BotService.action(this@MainActivity, BotService.ACTION_STOP) },
            )
            row(
                if (host.scheduleEnabled) button("Scheduler off") { BotService.action(this@MainActivity, BotService.ACTION_SCHEDULE_OFF); render() }
                else button("Scheduler on") { BotService.action(this@MainActivity, BotService.ACTION_SCHEDULE_ON); render() },
            )
            val mgr = runCatching { host.manager(cfg) }.getOrNull()
            val pendingTriage = mgr?.let { runCatching { it.triage.pendingCount() }.getOrDefault(0) } ?: 0
            label("Fix loop: ${if (cfg.fixLoop.enabled) "on" else "off"}; $pendingTriage run(s) waiting for triage" +
                if (!host.secrets.hasToken()) " (no GitHub token saved)" else "")
            row(
                button("Report now") { BotService.task(this@MainActivity, BotService.TASK_REPORT) }.also { it.isEnabled = cfg.fixLoop.enabled },
                button("Dry run") { BotService.task(this@MainActivity, BotService.TASK_DRY_RUN) },
            )
        }
        if (cfg.bots.isEmpty()) {
            card { label("No bots configured. Add one in Settings (for example vkhoahuynh-droid/fillwords).") }
        }
        val store = Store(host.dataDir, MANAGER_VERSION)
        for (b in cfg.bots) botCard(b, store)
    }

    private fun botCard(b: BotConfig, store: Store) = card {
        heading("${b.name}${if (!b.enabled) " (disabled)" else ""}")
        label("${b.repo} · ${b.source} · channel ${b.channel.id}")
        if (b.source == "bundled") {
            label("Bundled in the APK (libbot_${b.name}.so)")
        } else {
            val ch = store.loadState(b.name).channels[b.channel.id]
            label("Current: ${ch?.current ?: "none (sync first)"}   Previous: ${ch?.previous ?: "none"}")
            when (val h = ch?.health) {
                null -> {}
                is Health.Healthy -> badgeLine("Health", "healthy", GOOD)
                is Health.Pending -> badgeLine("Health", "pending (${h.consecutiveOk} clean, ${h.consecutiveFail} failed in a row)", WARN)
            }
            ch?.quarantined?.forEach { q -> badgeLine("Quarantined", "${q.version}: ${q.reason}", BAD) }
        }
        row(
            button("Sync") { BotService.task(this@MainActivity, BotService.TASK_SYNC, b.name) }.also { it.isEnabled = b.source == "release" },
            button("Run") { BotService.task(this@MainActivity, BotService.TASK_RUN, b.name) },
            button("Stop") { BotService.action(this@MainActivity, BotService.ACTION_STOP) },
        )
        row(
            button("Rollback") {
                confirm("Roll ${b.name} (${b.channel.id}) back to the previous version?") {
                    BotService.task(this@MainActivity, BotService.TASK_ROLLBACK, b.name, b.channel.id)
                }
            }.also { it.isEnabled = b.source == "release" },
            button("Unquarantine") { BotService.task(this@MainActivity, BotService.TASK_UNQUARANTINE, b.name, b.channel.id) }
                .also { it.isEnabled = b.source == "release" },
        )
    }

    // ---- Logs & runs -----------------------------------------------------------------------

    private fun logs() {
        val cfg = host.config()
        val mgr = runCatching { host.manager(cfg) }.getOrNull()
        val links = mgr?.let { runCatching { it.triage.issueLinks() }.getOrDefault(emptyMap()) } ?: emptyMap()
        card {
            heading("Recent runs")
            val runs = mgr?.collector?.history(25)?.reversed() ?: emptyList()
            if (runs.isEmpty()) label("No runs yet.")
            for (r in runs) {
                val color = when {
                    r.needsTriage -> BAD
                    r.outcome == "ok" -> GOOD
                    else -> NEUTRAL
                }
                badgeLine(r.outcome, "${r.bot} ${r.version} · ${r.levelsDone} level(s) · ${r.durationMs / 1000}s · ${r.runId}", color)
                if (r.needsTriage) label("  needs triage: ${r.triageReasons.joinToString("; ")}", small = true)
                links[r.runId]?.let { link ->
                    if (link.startsWith("https://")) row(button("Open issue") { openUrl(link) }) else label("  reported: $link", small = true)
                }
            }
        }
        card {
            heading("Live log")
            val lines = host.logSnapshot().takeLast(300)
            val tv = TextView(this@MainActivity).apply {
                text = if (lines.isEmpty()) "Nothing yet." else lines.joinToString("\n")
                typeface = Typeface.MONOSPACE
                textSize = 11f
                setTextIsSelectable(true)
            }
            val hs = HorizontalScrollView(this@MainActivity)
            hs.addView(tv)
            addToCard(hs)
        }
        scroll.post { scroll.fullScroll(View.FOCUS_DOWN) }
    }

    // ---- Settings --------------------------------------------------------------------------

    private fun settings() {
        val cfg = host.config()
        card {
            heading("GitHub token")
            label(if (host.secrets.hasToken()) "A token is saved (it is never shown again)." else "No token saved. Private bot repos and the fix loop need one.")
            label("Fine-grained token: Contents read + Issues write on the bot repos, Contents write on the diagnostics repo only.", small = true)
            val tokenField = field("", "github_pat_…", password = true)
            row(
                button("Save token") {
                    val t = tokenField.text.toString()
                    tokenField.setText("")
                    if (t.isBlank()) toast("Enter a token first") else {
                        host.secrets.setToken(t); toast("Token saved"); render()
                    }
                },
                button("Clear token") { host.secrets.clear(); toast("Token cleared"); render() },
            )
        }

        card {
            heading("Bots")
            label("One per line: owner/repo [stable|beta] [bundled]. The bot name is the repo name. Other per-bot keys (persistent_data_dir, input_mode, extra_args...) are kept and can be edited in Advanced.", small = true)
            val botsField = field(cfg.bots.joinToString("\n") { b ->
                listOfNotNull(b.repo, b.channel.id, if (b.source == "bundled") "bundled" else null).joinToString(" ")
            }, "vkhoahuynh-droid/fillwords beta", multiline = true)

            heading("Runner")
            label("Backend", small = true)
            val backend = RadioGroup(this@MainActivity).apply { orientation = RadioGroup.HORIZONTAL }
            val ids = BackendPreference.entries.associateWith { View.generateViewId() }
            for ((p, id) in ids) backend.addView(RadioButton(this@MainActivity).apply { this.id = id; text = p.id })
            backend.check(ids.getValue(cfg.backend))
            addToCard(backend)
            label("su path override (tried first; MuMu: /system/xbin/mu_bak)", small = true)
            val suField = field(cfg.suPath ?: "", "/system/xbin/mu_bak")
            val untested = check("Allow untested game versions (--allow-untested-version)", cfg.allowUntestedVersion)
            label("Max levels per run (empty = no limit)", small = true)
            val maxLevels = field(cfg.maxLevels?.toString() ?: "", "25", number = true)
            label("Schedule interval (minutes)", small = true)
            val interval = field(cfg.scheduleIntervalMinutes.toString(), "180", number = true)

            heading("Fix loop")
            val fixLoop = check("Report failures (bot-failure issues + diagnostic bundles)", cfg.fixLoop.enabled)
            label("Diagnostics repo (private; holds the bundle draft release)", small = true)
            val diag = field(cfg.fixLoop.diagnosticsRepo ?: "", "owner/bot-diagnostics")

            row(button("Save settings") {
                val parsed = parseBots(botsField.text.toString(), cfg) ?: return@button
                val chosen = ids.entries.firstOrNull { it.value == backend.checkedRadioButtonId }?.key ?: cfg.backend
                val next = cfg.copy(
                    bots = parsed,
                    backend = chosen,
                    suPath = suField.text.toString().trim().ifEmpty { null },
                    allowUntestedVersion = untested.isChecked,
                    maxLevels = maxLevels.text.toString().trim().toLongOrNull(),
                    scheduleIntervalMinutes = interval.text.toString().trim().toLongOrNull() ?: cfg.scheduleIntervalMinutes,
                    fixLoop = cfg.fixLoop.copy(enabled = fixLoop.isChecked, diagnosticsRepo = diag.text.toString().trim().ifEmpty { null }),
                )
                val errors = host.saveConfig(next)
                if (errors.isEmpty()) {
                    toast("Saved"); render()
                } else alert("Not saved", errors.joinToString("\n"))
            })
        }

        card {
            heading("Advanced (config.json)")
            label("Full configuration, including persistent_data_dir (Fillwords: --level-pack-dir), health_check and fix_loop keys. Unknown keys are refused.", small = true)
            val json = field(host.configText(), "", multiline = true, mono = true)
            row(button("Save JSON") {
                val errors = host.saveConfig(json.text.toString())
                if (errors.isEmpty()) {
                    toast("Saved"); render()
                } else alert("Not saved", errors.joinToString("\n"))
            })
        }
    }

    /** `owner/repo [stable|beta] [bundled]` per line; keeps other keys of bots that already exist. */
    private fun parseBots(text: String, cfg: ManagerConfig): List<BotConfig>? {
        val out = mutableListOf<BotConfig>()
        for ((i, raw) in text.lines().withIndex()) {
            val parts = raw.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
            if (parts.isEmpty()) continue
            val repo = parts[0]
            if (!ManagerConfig.isRepo(repo)) {
                alert("Not saved", "Line ${i + 1}: \"$repo\" is not owner/repo"); return null
            }
            var channel = Channel.STABLE
            var source = "release"
            for (p in parts.drop(1)) when (p) {
                "stable" -> channel = Channel.STABLE
                "beta" -> channel = Channel.BETA
                "bundled" -> source = "bundled"
                else -> {
                    alert("Not saved", "Line ${i + 1}: unknown word \"$p\""); return null
                }
            }
            val name = repo.substringAfter('/').lowercase()
            val existing = cfg.bot(name)
            out += (existing ?: BotConfig(name = name, repo = repo)).copy(repo = repo, channel = channel, source = source)
        }
        return out
    }

    // ---- small view helpers ----------------------------------------------------------------

    private var currentCard: LinearLayout? = null

    private fun card(build: LinearLayout.() -> Unit) {
        val c = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(12), dp(10), dp(12), dp(10))
            background = GradientDrawable().apply {
                cornerRadius = dp(10).toFloat()
                setColor(Color.argb(18, 0, 0, 0))
            }
        }
        currentCard = c
        c.build()
        currentCard = null
        content.addView(c, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            bottomMargin = dp(10)
        })
    }

    private fun addToCard(v: View) {
        (currentCard ?: content).addView(v)
    }

    private fun heading(s: String) = addToCard(TextView(this@MainActivity).apply {
        text = s; textSize = 17f; setTypeface(typeface, Typeface.BOLD); setPadding(0, dp(4), 0, dp(4))
    })

    private fun label(s: String, small: Boolean = false) = addToCard(TextView(this@MainActivity).apply {
        text = s; textSize = if (small) 12f else 14f; setPadding(0, dp(2), 0, dp(2))
    })

    private fun badgeLine(name: String, value: String, color: Int) {
        val line = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL; setPadding(0, dp(2), 0, dp(2)) }
        line.addView(TextView(this@MainActivity).apply {
            text = name
            textSize = 12f
            setTextColor(Color.WHITE)
            setPadding(dp(8), dp(2), dp(8), dp(2))
            background = GradientDrawable().apply { cornerRadius = dp(8).toFloat(); setColor(color) }
        })
        line.addView(TextView(this@MainActivity).apply { text = "  $value"; textSize = 14f })
        addToCard(line)
    }

    private fun button(label: String, onClick: () -> Unit) = Button(this@MainActivity).apply {
        text = label
        isAllCaps = false
        setOnClickListener { onClick() }
    }

    private fun row(vararg views: View?) {
        val r = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.HORIZONTAL }
        for (v in views.filterNotNull()) r.addView(v, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        addToCard(r)
    }

    private fun field(value: String, hint: String, password: Boolean = false, multiline: Boolean = false, number: Boolean = false, mono: Boolean = false): EditText {
        val e = EditText(this@MainActivity).apply {
            setText(value)
            this.hint = hint
            inputType = when {
                password -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                number -> InputType.TYPE_CLASS_NUMBER
                multiline -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                else -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            }
            if (multiline) {
                isSingleLine = false
                minLines = 3
                gravity = Gravity.TOP or Gravity.START
            }
            if (mono) {
                typeface = Typeface.MONOSPACE; textSize = 12f
            }
        }
        addToCard(e)
        return e
    }

    private fun check(label: String, checked: Boolean): CheckBox {
        val c = CheckBox(this@MainActivity).apply { text = label; isChecked = checked }
        addToCard(c)
        return c
    }

    private fun confirm(message: String, yes: () -> Unit) {
        android.app.AlertDialog.Builder(this@MainActivity).setMessage(message)
            .setPositiveButton("Yes") { _, _ -> yes() }
            .setNegativeButton("Cancel", null).show()
    }

    private fun alert(title: String, message: String) {
        android.app.AlertDialog.Builder(this@MainActivity).setTitle(title).setMessage(message).setPositiveButton("OK", null).show()
    }

    private fun toast(s: String) = ui.post { Toast.makeText(this@MainActivity, s, Toast.LENGTH_SHORT).show() }

    private fun openUrl(url: String) {
        runCatching { startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url))) }
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    private companion object {
        val GOOD = Color.rgb(46, 125, 50)
        val WARN = Color.rgb(239, 108, 0)
        val BAD = Color.rgb(198, 40, 40)
        val NEUTRAL = Color.rgb(97, 97, 97)
    }
}
