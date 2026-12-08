package com.botframework.manager.app

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.graphics.drawable.StateListDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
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
import com.botframework.manager.R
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

    /** Raw config.json editor in Settings, hidden until asked for. */
    private var showRawJson = false
    /** Bot names the Settings forms were built for; Settings re-renders only when they change. */
    private var settingsBots: List<String> = emptyList()
    /** Bot whose settings form is open on its Dashboard card; live refreshes pause while it holds input. */
    private var editingBot: String? = null

    private val onChange: () -> Unit = {
        if (!refreshQueued) {
            refreshQueued = true
            ui.postDelayed({
                refreshQueued = false
                // Settings holds unsaved form input: rebuild it only when discovery changed the bot list.
                // The Dashboard's open bot form likewise holds input until it is saved or closed.
                val editing = tab == Tab.DASHBOARD && editingBot != null
                if (!editing && (tab != Tab.SETTINGS || host.config().bots.map { it.name } != settingsBots)) render()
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
        val root = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Palette.CANVAS)
        }
        // Android 15 draws apps edge to edge; keep the header and the keyboard clear of the bars.
        root.setOnApplyWindowInsetsListener { v, insets ->
            if (Build.VERSION.SDK_INT >= 30) {
                val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                val ime = insets.getInsets(WindowInsets.Type.ime())
                v.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, ime.bottom))
            } else {
                @Suppress("DEPRECATION")
                v.setPadding(insets.systemWindowInsetLeft, insets.systemWindowInsetTop, insets.systemWindowInsetRight, insets.systemWindowInsetBottom)
            }
            insets
        }
        root.addView(header())
        root.addView(View(this@MainActivity).apply { setBackgroundColor(Palette.BORDER) }, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(1)))
        val bar = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.HORIZONTAL; setPadding(dp(16), dp(12), dp(16), dp(4)) }
        for ((i, t) in Tab.entries.withIndex()) {
            val b = Button(this@MainActivity).apply {
                text = t.title
                setOnClickListener { tab = t; editingBot = null; render() }
            }
            tabButtons[t] = b
            bar.addView(b, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                if (i > 0) marginStart = dp(8)
            })
        }
        root.addView(bar)
        scroll = ScrollView(this@MainActivity).apply { isVerticalScrollBarEnabled = false }
        content = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.VERTICAL; setPadding(dp(16), dp(8), dp(16), dp(24)) }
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
        // Back from the overlay permission screen: show the panel for a bot that is already running.
        if (host.activeOverlay != null) syncOverlayIfBusy()
        if (tab != Tab.SETTINGS && editingBot == null) render()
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
        for ((t, b) in tabButtons) style(b, if (t == tab) Kind.PRIMARY else Kind.TAB)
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
        val mgr = runCatching { host.manager(cfg) }.getOrNull()
        if (cfg.bots.isEmpty()) {
            card {
                heading("Get started")
                label("1. Paste your GitHub token in Settings")
                label("2. Tap Discover & Sync")
                label("Bots published as GitHub releases (with a bot.json) in repositories your token can read are added and installed automatically. No JSON editing needed.", small = true)
                host.lastDiscovery?.let { label(it, small = true) }
                row(
                    button("Open Settings") { tab = Tab.SETTINGS; render() },
                    button("Discover & Sync", Kind.PRIMARY) { discover() }.also { it.isEnabled = host.secrets.hasToken() },
                )
            }
        }
        card {
            heading("Backends")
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
                if (sz == ShizukuState.NO_PERMISSION) button("Grant Shizuku permission", Kind.PRIMARY) {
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
                button("Run all now", Kind.PRIMARY) { BotService.task(this@MainActivity, BotService.TASK_RUN) },
                button("Stop", Kind.DANGER) { BotService.action(this@MainActivity, BotService.ACTION_STOP) },
            )
            row(
                if (host.scheduleEnabled) button("Scheduler off") { BotService.action(this@MainActivity, BotService.ACTION_SCHEDULE_OFF); render() }
                else button("Scheduler on", Kind.PRIMARY) { BotService.action(this@MainActivity, BotService.ACTION_SCHEDULE_ON); render() },
            )
            overlayControls()
            val pendingTriage = mgr?.let { runCatching { it.triage.pendingCount() }.getOrDefault(0) } ?: 0
            label("Fix loop: ${if (cfg.fixLoop.enabled) "on" else "off"}; $pendingTriage run(s) waiting for triage" +
                if (!host.secrets.hasToken()) " (no GitHub token saved)" else "")
            row(
                button("Report now", Kind.PRIMARY) { BotService.task(this@MainActivity, BotService.TASK_REPORT) }.also { it.isEnabled = cfg.fixLoop.enabled },
                button("Dry run") { BotService.task(this@MainActivity, BotService.TASK_DRY_RUN) },
            )
            if (cfg.bots.isNotEmpty()) {
                row(button("Discover bots") { discover() })
                host.lastDiscovery?.let { label(it, small = true) }
            }
        }
        val store = Store(host.dataDir, MANAGER_VERSION)
        // Last in-game level each bot reported (level_done.label), newest run first.
        val lastLabels = mutableMapOf<String, String>()
        mgr?.collector?.history(50)?.asReversed()?.forEach { r -> r.lastLevelLabel?.let { lastLabels.putIfAbsent(r.bot, it) } }
        if (editingBot != null && cfg.bot(editingBot!!) == null) editingBot = null
        for (b in cfg.bots) {
            botCard(b, store, lastLabels[b.name])
            if (editingBot == b.name) botEditor(b)
        }
    }

    /** Floating status panel: permission, on/off toggle. A running bot's panel follows the toggle at once. */
    private fun overlayControls() {
        val granted = Settings.canDrawOverlays(this@MainActivity)
        when {
            !granted -> badgeLine("Floating panel", "permission needed", WARN)
            host.overlayEnabled -> badgeLine("Floating panel", "on (shown over the game while a bot runs)", GOOD)
            else -> badgeLine("Floating panel", "off", NEUTRAL)
        }
        row(
            if (!granted) button("Grant overlay permission", Kind.PRIMARY) {
                runCatching {
                    startActivity(Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:$packageName")))
                }.onFailure { toast("Cannot open the overlay permission screen: ${it.message}") }
            } else if (host.overlayEnabled) button("Overlay off") { setOverlayEnabled(false) }
            else button("Overlay on", Kind.PRIMARY) { setOverlayEnabled(true) },
        )
    }

    private fun setOverlayEnabled(on: Boolean) {
        host.overlayEnabled = on
        syncOverlayIfBusy()
        render()
    }

    /** Lets a running bot's panel pick up a new toggle or a just-granted permission. */
    private fun syncOverlayIfBusy() {
        if (host.busy) runCatching { BotService.action(this@MainActivity, BotService.ACTION_OVERLAY_SYNC) }
    }

    private fun discover() {
        if (!host.secrets.hasToken()) {
            toast("Save a GitHub token in Settings first")
            tab = Tab.SETTINGS; render(); return
        }
        toast("Discovering bots…")
        BotService.task(this@MainActivity, BotService.TASK_DISCOVER)
    }

    private fun botCard(b: BotConfig, store: Store, lastLabel: String?) = card {
        heading("${b.name}${if (!b.enabled) " (disabled)" else ""}")
        label("${b.repo} · ${b.source} · channel ${b.channel.id}")
        b.targetLevel?.takeIf { it > 0 }?.let { badgeLine("Target: Lv $it", "stops when the game reaches level $it", INFO) }
        lastLabel?.let { badgeLine("Last level", "Lv $it completed", NEUTRAL) }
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
            button("Run", Kind.PRIMARY) { BotService.task(this@MainActivity, BotService.TASK_RUN, b.name) },
            button("Stop", Kind.DANGER) { BotService.action(this@MainActivity, BotService.ACTION_STOP) },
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
        val open = editingBot == b.name
        row(button(if (open) "Close settings" else "Settings") { editingBot = if (open) null else b.name; render() })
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
                val lastLevel = r.lastLevelLabel?.let { " · last Lv $it" } ?: ""
                badgeLine(r.outcome, "${r.bot} ${r.version} · ${r.levelsDone} level(s)$lastLevel · ${r.durationMs / 1000}s · ${r.runId}", color)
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
                setTextColor(Palette.LOG_TEXT)
                setLineSpacing(0f, 1.15f)
                setTextIsSelectable(true)
            }
            val hs = HorizontalScrollView(this@MainActivity).apply {
                isHorizontalScrollBarEnabled = false
                setPadding(dp(12), dp(10), dp(12), dp(10))
                background = rounded(Palette.LOG_SURFACE, dp(10), Palette.BORDER)
            }
            hs.addView(tv)
            addToCard(hs, topMargin = dp(6))
        }
        scroll.post { scroll.fullScroll(View.FOCUS_DOWN) }
    }

    // ---- Settings --------------------------------------------------------------------------

    private fun settings() {
        val cfg = host.config()
        card {
            heading("GitHub token")
            label(if (host.secrets.hasToken()) "A token is saved (it is never shown again)." else "No token saved. Private bot repos and the fix loop need one.")
            label("Fine-grained token: Contents read + Issues write on the bot repos. Add Contents write on the diagnostics repo only if you leave the diagnostics token below empty.", small = true)
            val tokenField = field("", "github_pat_…", password = true)
            row(
                button("Save token", Kind.PRIMARY) {
                    val t = tokenField.text.toString()
                    tokenField.setText("")
                    if (t.isBlank()) toast("Enter a token first") else {
                        host.secrets.setToken(t)
                        // Zero-JSON setup: find the token's bots and install them right away.
                        toast("Token saved. Discovering bots…")
                        BotService.task(this@MainActivity, BotService.TASK_DISCOVER)
                        render()
                    }
                },
                button("Clear token", Kind.DANGER) { host.secrets.clear(); toast("Token cleared"); render() },
            )
        }

        card {
            heading("Diagnostics GitHub token (optional)")
            label(
                if (host.secrets.hasDiagnosticsToken()) "A diagnostics token is saved (it is never shown again). Bundle uploads use it."
                else "None saved: bundle uploads use the main token above.",
            )
            label("Fine-grained token for the diagnostics repo only: Contents read + write. Used only for the diagnostic bundle draft release; issues and sync keep using the main token.", small = true)
            val diagField = field("", "github_pat_…", password = true)
            row(
                button("Save diagnostics token", Kind.PRIMARY) {
                    val t = diagField.text.toString()
                    diagField.setText("")
                    if (t.isBlank()) toast("Enter a token first") else {
                        host.secrets.setDiagnosticsToken(t)
                        toast("Diagnostics token saved")
                        render()
                    }
                },
                button("Clear diagnostics token", Kind.DANGER) {
                    host.secrets.clearDiagnosticsToken(); toast("Diagnostics token cleared"); render()
                },
            )
        }

        settingsBots = cfg.bots.map { it.name }
        card {
            heading("Bots")
            label(
                if (cfg.bots.isEmpty()) "No bots yet. Save your token above (discovery starts by itself), or tap Discover & Sync."
                else "Discover & Sync adds bots from repositories your token can read; bots already listed keep their settings.",
                small = true,
            )
            host.lastDiscovery?.let { label(it, small = true) }
            row(button("Discover & Sync", Kind.PRIMARY) { discover() })
        }
        if (cfg.bots.isNotEmpty()) card {
            label("Each bot's own settings (channel, levels, run time) are under Settings on its Dashboard card.", small = true)
        }
        card {
            heading("Add a bot by repository")
            label("Only needed for a repository discovery does not see. The bot name is the repository name.", small = true)
            val repoField = field("", "owner/repo")
            row(button("Add bot") {
                val repo = repoField.text.toString().trim()
                if (!ManagerConfig.isRepo(repo)) {
                    alert("Not added", "\"$repo\" is not owner/repo"); return@button
                }
                val now = host.config()
                val name = repo.substringAfter('/').lowercase()
                if (now.bot(name) != null) {
                    alert("Not added", "A bot named $name is already configured"); return@button
                }
                saveConfig(now.copy(bots = now.bots + BotConfig(name = name, repo = repo)), "Added $name")
            })
        }

        card {
            heading("Runner")
            label("Backend", small = true)
            val backend = RadioGroup(this@MainActivity).apply { orientation = RadioGroup.HORIZONTAL }
            val ids = BackendPreference.entries.associateWith { View.generateViewId() }
            for ((p, id) in ids) backend.addView(RadioButton(this@MainActivity).apply {
                this.id = id; text = p.id; setTextColor(Palette.TEXT); buttonTintList = toggleTint(); setPadding(dp(4), 0, dp(16), 0)
            })
            backend.check(ids.getValue(cfg.backend))
            addToCard(backend)
            label("su path override (tried first; MuMu: /system/xbin/mu_bak)", small = true)
            val suField = field(cfg.suPath ?: "", "/system/xbin/mu_bak")
            val untested = check("Allow untested game versions (--allow-untested-version)", cfg.allowUntestedVersion)
            val syncFirst = check("Sync before a manual Run (picks up published fixes)", cfg.syncBeforeRun)
            label("Max levels per run (empty = no limit)", small = true)
            val maxLevels = field(cfg.maxLevels?.toString() ?: "", "25", number = true)
            label("Schedule interval (minutes)", small = true)
            val interval = field(cfg.scheduleIntervalMinutes.toString(), "180", number = true)

            heading("Fix loop")
            val fixLoop = check("Report failures (bot-failure issues + diagnostic bundles)", cfg.fixLoop.enabled)
            label("Diagnostics repo (private; holds the bundle draft release)", small = true)
            val diag = field(cfg.fixLoop.diagnosticsRepo ?: "", "owner/bot-diagnostics")

            row(button("Save settings", Kind.PRIMARY) {
                val chosen = ids.entries.firstOrNull { it.value == backend.checkedRadioButtonId }?.key ?: cfg.backend
                // Re-read so bots saved or discovered since this tab opened are kept.
                val next = host.config().copy(
                    backend = chosen,
                    suPath = suField.text.toString().trim().ifEmpty { null },
                    allowUntestedVersion = untested.isChecked,
                    syncBeforeRun = syncFirst.isChecked,
                    maxLevels = maxLevels.text.toString().trim().toLongOrNull(),
                    scheduleIntervalMinutes = interval.text.toString().trim().toLongOrNull() ?: cfg.scheduleIntervalMinutes,
                    fixLoop = cfg.fixLoop.copy(enabled = fixLoop.isChecked, diagnosticsRepo = diag.text.toString().trim().ifEmpty { null }),
                )
                saveConfig(next, "Saved")
            })
        }

        card {
            heading("Advanced: Raw JSON")
            label("The whole config.json, for keys without a form (persistent_data_dir, input_mode, extra_args, health_check...). Unknown keys are refused.", small = true)
            row(button(if (showRawJson) "Hide raw JSON" else "Show raw JSON") { showRawJson = !showRawJson; render() })
            if (showRawJson) {
                val json = field(host.configText(), "", multiline = true, mono = true)
                row(button("Save JSON", Kind.PRIMARY) {
                    val errors = host.saveConfig(json.text.toString())
                    if (errors.isEmpty()) {
                        toast("Saved"); render()
                    } else alert("Not saved", errors.joinToString("\n"))
                })
            }
        }
    }

    /** Simple per-bot form: enabled, channel, max levels, target level, run/stall limits. Other keys are kept as they are. */
    private fun botEditor(b: BotConfig) = card {
        heading(b.name)
        label("${b.repo} · ${if (b.source == "bundled") "bundled in the APK" else "GitHub releases"}", small = true)
        val enabled = check("Enabled", b.enabled)
        label("Channel", small = true)
        val channel = choice(Channel.entries.map { it.id }, b.channel.id)
        if (b.source == "bundled") {
            for (i in 0 until channel.childCount) channel.getChildAt(i).isEnabled = false
        }
        label("Max levels per run (empty = the runner default)", small = true)
        val maxLevels = field(b.maxLevels?.toString() ?: "", "25", number = true)
        label("Target level (stop at)", small = true)
        val target = field(b.targetLevel?.takeIf { it > 0 }?.toString() ?: "", "e.g. 331", number = true)
        label("The bot stops once the game shows this level, before playing it. Empty = no target.", small = true)
        label("Max run time (minutes, empty = global ${host.config().maxRunSecs / 60})", small = true)
        val maxRun = field(b.maxRunSecs?.let { (it / 60).toString() } ?: "", "180", number = true)
        label("Stall timeout (seconds without progress, empty = global ${host.config().stallTimeoutSecs})", small = true)
        val stall = field(b.stallTimeoutSecs?.toString() ?: "", "180", number = true)
        row(
            button("Save", Kind.PRIMARY) {
                val max = optionalNumber(maxLevels.text.toString(), "Max levels") ?: return@button
                val tgt = optionalNumber(target.text.toString(), "Target level") ?: return@button
                val run = optionalNumber(maxRun.text.toString(), "Max run time") ?: return@button
                val stl = optionalNumber(stall.text.toString(), "Stall timeout") ?: return@button
                if ((run.value ?: 1) <= 0 || (stl.value ?: 1) <= 0) {
                    alert("Not saved", "Max run time and stall timeout must be positive (or empty)"); return@button
                }
                val now = host.config()
                if (now.bot(b.name) == null) {
                    alert("Not saved", "${b.name} is no longer configured"); return@button
                }
                val updated = now.bots.map {
                    if (it.name != b.name) it else it.copy(
                        enabled = enabled.isChecked,
                        channel = Channel.parse(selected(channel) ?: "") ?: it.channel,
                        maxLevels = max.value,
                        targetLevel = tgt.value?.takeIf { v -> v > 0 },
                        maxRunSecs = run.value?.let { v -> v * 60 },
                        stallTimeoutSecs = stl.value,
                    )
                }
                editingBot = null
                saveConfig(now.copy(bots = updated), "Saved ${b.name}")
            },
            button("Remove", Kind.DANGER) {
                confirm("Remove ${b.name} from this manager? Installed versions stay on disk until the next cleanup.") {
                    val now = host.config()
                    editingBot = null
                    saveConfig(now.copy(bots = now.bots.filter { it.name != b.name }), "Removed ${b.name}")
                }
            },
        )
    }

    /** A number field's value: empty = none. Returns null (after an alert) when it is not a whole number. */
    private class NumberInput(val value: Long?)

    private fun optionalNumber(text: String, what: String): NumberInput? {
        val t = text.trim()
        if (t.isEmpty()) return NumberInput(null)
        val n = t.toLongOrNull()
        if (n == null || n < 0) {
            alert("Not saved", "$what must be a whole number (or empty)"); return null
        }
        return NumberInput(n)
    }

    private fun saveConfig(cfg: ManagerConfig, ok: String) {
        val errors = host.saveConfig(cfg)
        if (errors.isEmpty()) {
            toast(ok); render()
        } else alert("Not saved", errors.joinToString("\n"))
    }

    /** Horizontal radio choice; read it back with [selected]. */
    private fun choice(options: List<String>, current: String): RadioGroup {
        val group = RadioGroup(this@MainActivity).apply { orientation = RadioGroup.HORIZONTAL }
        for (o in options) {
            val rb = RadioButton(this@MainActivity).apply {
                id = View.generateViewId(); text = o; tag = o
                setTextColor(Palette.TEXT); buttonTintList = toggleTint(); setPadding(dp(4), 0, dp(16), 0)
            }
            group.addView(rb)
            if (o == current) group.check(rb.id)
        }
        addToCard(group)
        return group
    }

    private fun selected(group: RadioGroup): String? =
        group.findViewById<RadioButton>(group.checkedRadioButtonId)?.tag as? String

    // ---- small view helpers ----------------------------------------------------------------

    private var currentCard: LinearLayout? = null

    private fun header() = LinearLayout(this@MainActivity).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        setPadding(dp(20), dp(14), dp(20), dp(14))
        setBackgroundColor(Palette.CANVAS)
        addView(View(this@MainActivity).apply { background = rounded(Palette.BRAND, dp(6)) }, LinearLayout.LayoutParams(dp(12), dp(12)).apply {
            marginEnd = dp(10)
        })
        addView(TextView(this@MainActivity).apply {
            text = getString(R.string.app_name)
            textSize = 20f
            setTextColor(Palette.TEXT)
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
        }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        addView(TextView(this@MainActivity).apply {
            text = "v$MANAGER_VERSION"
            textSize = 12f
            setTextColor(Palette.TEXT_2)
            setPadding(dp(10), dp(4), dp(10), dp(4))
            background = rounded(Palette.SURFACE, dp(100), Palette.SURFACE_BORDER)
        })
    }

    private fun card(build: LinearLayout.() -> Unit) {
        val c = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(14), dp(16), dp(16))
            background = rounded(Palette.CARD, dp(14), Palette.BORDER)
        }
        currentCard = c
        c.build()
        currentCard = null
        content.addView(c, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(6)
            bottomMargin = dp(6)
        })
    }

    private fun addToCard(v: View, topMargin: Int = 0) {
        (currentCard ?: content).addView(v, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            this.topMargin = topMargin
        })
    }

    /** Card title; later headings in the same card start a new section with more space above. */
    private fun heading(s: String) {
        val first = (currentCard?.childCount ?: 0) == 0
        addToCard(TextView(this@MainActivity).apply {
            text = s
            textSize = 17f
            setTextColor(Palette.TEXT)
            typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
            setPadding(0, 0, 0, dp(6))
        }, topMargin = if (first) 0 else dp(18))
    }

    private fun label(s: String, small: Boolean = false) = addToCard(TextView(this@MainActivity).apply {
        text = s
        textSize = if (small) 12f else 14f
        setTextColor(if (small) Palette.TEXT_2 else Palette.TEXT)
        setLineSpacing(0f, 1.1f)
        setPadding(0, dp(3), 0, dp(3))
    })

    /** A tinted status pill (name) followed by its value. */
    private fun badgeLine(name: String, value: String, color: Int) {
        val line = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL; setPadding(0, dp(4), 0, dp(4)) }
        val neutral = color == NEUTRAL
        line.addView(TextView(this@MainActivity).apply {
            text = name
            textSize = 12f
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setTextColor(if (neutral) Palette.TEXT_2 else color)
            setPadding(dp(10), dp(3), dp(10), dp(3))
            background = if (neutral) rounded(Palette.SURFACE, dp(100), Palette.SURFACE_BORDER)
            else rounded(Color.argb(0x2E, Color.red(color), Color.green(color), Color.blue(color)), dp(100))
        })
        line.addView(TextView(this@MainActivity).apply {
            text = value
            textSize = 14f
            setTextColor(Palette.TEXT)
        }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = dp(10) })
        addToCard(line)
    }

    private enum class Kind { PRIMARY, SECONDARY, DANGER, TAB }

    private fun button(label: String, kind: Kind = Kind.SECONDARY, onClick: () -> Unit) = Button(this@MainActivity).apply {
        text = label
        setOnClickListener { onClick() }
        style(this, kind)
    }

    /** Pill-shaped button; disabled buttons dim through state lists, so `isEnabled` alone is enough. */
    private fun style(b: Button, kind: Kind) {
        val (fill, stroke, textColor) = when (kind) {
            Kind.PRIMARY -> Triple(Palette.BRAND, null, Palette.TEXT)
            Kind.DANGER -> Triple(Palette.DANGER, null, Palette.TEXT)
            Kind.SECONDARY -> Triple(Palette.SURFACE, Palette.SURFACE_BORDER, Palette.TEXT)
            Kind.TAB -> Triple(Palette.SURFACE, Palette.SURFACE_BORDER, Palette.TEXT_2)
        }
        val disabled = intArrayOf(-android.R.attr.state_enabled)
        val shape = GradientDrawable().apply {
            cornerRadius = dp(100).toFloat()
            setColor(ColorStateList(arrayOf(disabled, intArrayOf()), intArrayOf(Palette.DISABLED, fill)))
            if (stroke != null) setStroke(dp(1), ColorStateList(arrayOf(disabled, intArrayOf()), intArrayOf(Palette.DISABLED, stroke)))
        }
        b.background = RippleDrawable(ColorStateList.valueOf(Color.argb(0x40, 255, 255, 255)), shape, null)
        b.setTextColor(ColorStateList(arrayOf(disabled, intArrayOf()), intArrayOf(Palette.TEXT_DISABLED, textColor)))
        b.isAllCaps = false
        b.textSize = 14f
        b.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        b.stateListAnimator = null
        b.minWidth = 0; b.minimumWidth = 0
        b.minHeight = dp(42); b.minimumHeight = dp(42)
        b.setPadding(dp(12), dp(8), dp(12), dp(8))
    }

    private fun row(vararg views: View?) {
        val r = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.HORIZONTAL }
        for ((i, v) in views.filterNotNull().withIndex()) r.addView(v, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
            if (i > 0) marginStart = dp(8)
        })
        addToCard(r, topMargin = dp(10))
    }

    private fun rounded(fill: Int, radius: Int, stroke: Int? = null) = GradientDrawable().apply {
        cornerRadius = radius.toFloat()
        setColor(fill)
        if (stroke != null) setStroke(dp(1), stroke)
    }

    private fun toggleTint() = ColorStateList(
        arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf()),
        intArrayOf(Palette.BRAND, Palette.HINT),
    )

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
            setTextColor(Palette.TEXT)
            setHintTextColor(Palette.HINT)
            setPadding(dp(14), dp(10), dp(14), dp(10))
            background = StateListDrawable().apply {
                addState(intArrayOf(android.R.attr.state_focused), rounded(Palette.SURFACE, dp(10), Palette.BRAND))
                addState(intArrayOf(), rounded(Palette.SURFACE, dp(10), Palette.SURFACE_BORDER))
            }
        }
        addToCard(e, topMargin = dp(4))
        return e
    }

    private fun check(label: String, checked: Boolean): CheckBox {
        val c = CheckBox(this@MainActivity).apply {
            text = label; isChecked = checked; setTextColor(Palette.TEXT); buttonTintList = toggleTint()
        }
        addToCard(c, topMargin = dp(6))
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

    /** Coinbase-style dark palette (see res/values/colors.xml). */
    private object Palette {
        val CANVAS = Color.parseColor("#0A0B0D")
        val CARD = Color.parseColor("#141519")
        val BORDER = Color.parseColor("#262930")
        val BRAND = Color.parseColor("#0052FF")
        val SURFACE = Color.parseColor("#1E2025")
        val SURFACE_BORDER = Color.parseColor("#2F333D")
        val DANGER = Color.parseColor("#CF202F")
        val TEXT = Color.parseColor("#FFFFFF")
        val TEXT_2 = Color.parseColor("#8A919E")
        val HINT = Color.parseColor("#6E7582")
        val LOG_TEXT = Color.parseColor("#C9D1D9")
        val LOG_SURFACE = Color.parseColor("#0F1115")
        val DISABLED = Color.parseColor("#17191D")
        val TEXT_DISABLED = Color.parseColor("#4A4F59")
    }

    private companion object {
        val GOOD = Color.parseColor("#05B169")
        val WARN = Color.parseColor("#F7931A")
        val BAD = Color.parseColor("#CF202F")
        val NEUTRAL = Color.parseColor("#8A919E")
        /** Lighter brand blue: readable as pill text on the dark canvas. */
        val INFO = Color.parseColor("#578BFA")
    }
}
