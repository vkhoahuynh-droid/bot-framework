package com.botframework.manager.app

import android.content.Context
import com.botframework.manager.backend.AndroidBackends
import com.botframework.manager.backend.AndroidBundled
import com.botframework.manager.backend.AndroidDevice
import com.botframework.manager.core.Bundles
import com.botframework.manager.core.GitHubClient
import com.botframework.manager.core.Manager
import com.botframework.manager.core.ManagerConfig
import com.botframework.manager.core.ManagerException
import com.botframework.manager.core.OverlayState
import com.botframework.manager.core.Util
import com.botframework.manager.core.text
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Process-wide state shared by the UI and the foreground service: the config file, the token
 * store, the live log and the current run state. Managers are built fresh for each pass so a
 * saved config or token takes effect on the next pass.
 */
class Host(private val ctx: Context) {
    val dataDir = File(ctx.filesDir, "data")
    private val configFile = File(ctx.filesDir, "config.json")
    val secrets = SecretStore(ctx)
    private val prefs = ctx.getSharedPreferences("runtime", Context.MODE_PRIVATE)

    /** Set by Stop; the runner kills the bot's process tree when it sees it. */
    val cancel = AtomicBoolean(false)

    @Volatile var status: String = "Idle"
        private set
    @Volatile var busy: Boolean = false
        private set
    @Volatile var lastRootProbe: String? = null
        private set
    @Volatile var rootProbed: Boolean = false
        private set
    /** Summary of the last bot discovery (shown on the Dashboard), e.g. `Discovered 1 bot: fillwords (beta)`. */
    @Volatile var lastDiscovery: String? = null

    private val logLines = ArrayDeque<String>()
    private val listeners = CopyOnWriteArrayList<() -> Unit>()

    var scheduleEnabled: Boolean
        get() = prefs.getBoolean("schedule_enabled", false)
        set(v) = prefs.edit().putBoolean("schedule_enabled", v).apply()
    var lastPassTs: Long
        get() = prefs.getLong("last_pass_ts", 0)
        set(v) = prefs.edit().putLong("last_pass_ts", v).apply()
    var lastPollTs: Long
        get() = prefs.getLong("last_poll_ts", 0)
        set(v) = prefs.edit().putLong("last_poll_ts", v).apply()
    /** Show the floating status panel over the game while a bot runs (needs the overlay permission). */
    var overlayEnabled: Boolean
        get() = prefs.getBoolean("overlay_enabled", true)
        set(v) = prefs.edit().putBoolean("overlay_enabled", v).apply()

    /** What the floating panel shows for the bot running now; null when no bot runs. */
    @Volatile var activeOverlay: OverlayState? = null
        private set

    fun setOverlay(state: OverlayState?) {
        activeOverlay = state
        changed()
    }

    fun addListener(l: () -> Unit) = listeners.add(l)
    fun removeListener(l: () -> Unit) = listeners.remove(l)
    private fun changed() = listeners.forEach { runCatching { it() } }

    /** Appends to the live log. Lines are scrubbed of every saved token before they are kept. */
    fun log(line: String) {
        val clean = Bundles.scrubText(line, secrets.allTokens())
        val stamped = SimpleDateFormat("HH:mm:ss", Locale.US).format(Date()) + " " + clean
        synchronized(logLines) {
            logLines.addLast(stamped)
            while (logLines.size > MAX_LOG) logLines.removeFirst()
        }
        changed()
    }

    fun logSnapshot(): List<String> = synchronized(logLines) { logLines.toList() }

    /** Every root probe (from a run or the Dashboard button) lands here so the badge reflects it. */
    fun recordRootProbe(su: String?) {
        lastRootProbe = su
        rootProbed = true
        log("[backend] root: ${su ?: "not available"}")
    }

    fun setBusy(b: Boolean, s: String) {
        busy = b
        status = s
        changed()
    }

    fun config(): ManagerConfig = try {
        if (configFile.isFile) ManagerConfig.parse(configFile.readText()) else ManagerConfig()
    } catch (e: ManagerException) {
        log("[config] ${configFile.name} is invalid, using defaults: ${e.text}")
        ManagerConfig()
    }

    fun configText(): String = if (configFile.isFile) configFile.readText() else ManagerConfig().toJsonText()

    /** Validates and saves; returns the problems found (nothing is saved then). */
    fun saveConfig(text: String): List<String> = try {
        val cfg = ManagerConfig.parse(text)
        Util.writeAtomic(configFile, cfg.toJsonText())
        changed()
        emptyList()
    } catch (e: ManagerException) {
        e.text.split("; ")
    }

    fun saveConfig(cfg: ManagerConfig): List<String> = saveConfig(cfg.toJsonText())

    fun manager(cfg: ManagerConfig = config()): Manager {
        val token = secrets.token()
        val gh = GitHubClient(cfg.apiBase, token)
        // Optional separate token for bundle uploads to the diagnostics repo; blank = main token.
        val diagToken = secrets.diagnosticsToken()
        return Manager(
            dataDir = dataDir,
            config = cfg,
            source = gh,
            github = gh,
            diagnosticsGithub = diagToken?.let { GitHubClient(cfg.apiBase, it) },
            secrets = listOfNotNull(token, diagToken),
            backends = AndroidBackends(::recordRootProbe),
            device = AndroidDevice(ctx),
            bundled = AndroidBundled(ctx),
            log = ::log,
            repos = gh.takeIf { it.hasToken() },
        )
    }

    companion object {
        private const val MAX_LOG = 600

        @Volatile private var instance: Host? = null

        fun get(ctx: Context): Host = instance ?: synchronized(this) {
            instance ?: Host(ctx.applicationContext).also { instance = it }
        }
    }
}
