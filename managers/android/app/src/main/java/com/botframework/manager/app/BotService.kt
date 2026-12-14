package com.botframework.manager.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.botframework.manager.R
import com.botframework.manager.core.Channel
import com.botframework.manager.core.Manager
import com.botframework.manager.core.ManagerConfig
import com.botframework.manager.core.ManagerException
import com.botframework.manager.core.OverlayState
import com.botframework.manager.core.Util
import com.botframework.manager.core.text
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit

/**
 * Foreground service that does all manager work off the UI: sync, run now, report triage, and
 * the scheduler (one pass over all enabled bots every `schedule_interval_minutes`, a release poll
 * every `poll_interval_secs`). It shows a persistent notification with a Stop action and holds a
 * partial wake lock while a task runs. Work runs on one thread, so bots never overlap.
 */
class BotService : Service() {
    private lateinit var host: Host
    private val worker = Executors.newSingleThreadExecutor { r -> Thread(r, "bot-manager-worker") }
    private val ticker: ScheduledExecutorService = Executors.newSingleThreadScheduledExecutor { r -> Thread(r, "bot-manager-ticker") }
    private var tick: ScheduledFuture<*>? = null
    @Volatile private var pending = 0
    @Volatile private var generation = 0
    private var wakeLock: PowerManager.WakeLock? = null
    private lateinit var overlay: FloatingOverlay

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        host = Host.get(this)
        overlay = FloatingOverlay(this) { requestStop("overlay tap") }
        createChannel()
    }

    private fun requestStop(source: String = "notification") {
        generation++
        host.scheduleEnabled = false
        host.cancel.set(true)
        clearOverlay()
        host.log("[service] stop requested ($source)")
        toast("Stopping bot")
        tick?.cancel(false)
        stopIfIdle()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        startInForeground(host.status)
        when (intent?.action) {
            ACTION_STOP -> requestStop("stop action")
            ACTION_SCHEDULE_ON -> {
                host.scheduleEnabled = true
                host.log("[service] scheduler on")
            }
            ACTION_SCHEDULE_OFF -> {
                host.scheduleEnabled = false
                host.log("[service] scheduler off")
                stopIfIdle()
            }
            ACTION_OVERLAY_SYNC -> syncOverlay()
            ACTION_TASK -> intent.getStringExtra(EXTRA_TASK)?.let { enqueue(it, intent.getStringExtra(EXTRA_BOT), intent.getStringExtra(EXTRA_CHANNEL)) }
            else -> {} // restart after process death or boot: just resume the scheduler
        }
        if (host.scheduleEnabled && tick == null) {
            tick = ticker.scheduleWithFixedDelay({ schedulerTick() }, 2, 30, TimeUnit.SECONDS)
        }
        if (!host.scheduleEnabled && pending == 0 && intent?.action != ACTION_TASK) stopIfIdle()
        return START_STICKY
    }

    private fun schedulerTick() {
        if (!host.scheduleEnabled || pending > 0) return
        val cfg = host.config()
        val now = Util.nowMs()
        if (now - host.lastPollTs >= cfg.pollIntervalSecs * 1000) {
            host.lastPollTs = now
            enqueue(TASK_SYNC, null, null)
        }
        if (now - host.lastPassTs >= cfg.scheduleIntervalMinutes * 60_000) {
            host.lastPassTs = now
            // The scheduler already syncs every poll_interval_secs, so its passes skip the pre-run sync.
            enqueue(TASK_RUN, null, null, scheduled = true)
        }
    }

    @Synchronized
    private fun enqueue(task: String, bot: String?, channel: String?, scheduled: Boolean = false) {
        pending++
        val gen = generation
        worker.execute {
            try {
                // Stop drops everything queued before it.
                if (gen == generation) runTask(task, bot, channel, scheduled)
            } catch (e: Throwable) {
                host.log("[service] $task failed: ${e.text}")
            } finally {
                synchronized(this) { pending-- }
                host.setBusy(false, if (host.scheduleEnabled) "Scheduler on, idle" else "Idle")
                updateNotification(host.status)
                stopIfIdle()
            }
        }
    }

    private fun runTask(task: String, bot: String?, channel: String?, scheduled: Boolean) {
        val cfg = host.config()
        val mgr = host.manager(cfg)
        // Per-bot limits can exceed the global one, and "run all" runs the enabled bots back to back.
        val runSecs = cfg.bots.filter { it.enabled }.sumOf { cfg.maxRunSecsFor(it) }.coerceAtLeast(cfg.maxRunSecs)
        acquireWakeLock(runSecs * 1000 + 30 * 60_000)
        try {
            when (task) {
                TASK_SYNC -> {
                    status("Syncing releases")
                    mgr.sync(bot)
                    if (cfg.fixLoop.enabled) mgr.reportTriage(false)
                }
                TASK_DISCOVER -> discoverAndSync(mgr)
                TASK_RUN -> {
                    host.cancel.set(false)
                    // A manual Run picks up a published fix first (best effort; never blocks the run).
                    if (!scheduled && cfg.syncBeforeRun) {
                        status("Syncing before run")
                        mgr.syncBeforeRun(bot)
                    }
                    status(if (bot != null) "Running $bot" else "Running all bots")
                    // Floating panel state for the bot running now (worker thread only).
                    var panel: OverlayState? = bot?.let { startPanel(cfg, it) }
                    panel?.let(::pushOverlay)
                    try {
                        val records = mgr.runOnce(bot, host.cancel) { live ->
                            var p = panel
                            if (p == null || p.bot != live.bot) p = startPanel(cfg, live.bot)
                            if (live.event != null) {
                                status("${live.bot}: ${live.event["event"]}" + (live.event["level"]?.let { " $it" } ?: ""))
                                p = p.onEvent(live.event)
                            }
                            if (p != panel) {
                                panel = p
                                pushOverlay(p)
                            }
                            host.log("[${live.bot}] ${live.line.take(400)}")
                        }
                        if (bot == null) host.lastPassTs = Util.nowMs()
                        host.log("[pass] ${records.size} run(s): " + records.joinToString { "${it.bot}=${it.outcome}" })
                    } finally {
                        clearOverlay()
                    }
                }
                TASK_REPORT -> {
                    status("Reporting triage")
                    mgr.reportTriage(false)
                }
                TASK_DRY_RUN -> {
                    status("Triage dry run")
                    mgr.reportTriage(true)
                }
                TASK_ROLLBACK -> {
                    val b = bot ?: return
                    val ch = Channel.parse(channel ?: "") ?: cfg.bot(b)?.channel ?: Channel.STABLE
                    runCatching { mgr.store.rollback(b, ch) }
                        .onSuccess { (from, to) -> host.log("[rollback] $b (${ch.id}): $from -> $to") }
                        .onFailure { host.log("[rollback] $b: ${it.text}") }
                }
                TASK_UNQUARANTINE -> {
                    val b = bot ?: return
                    val ch = Channel.parse(channel ?: "") ?: cfg.bot(b)?.channel ?: Channel.STABLE
                    val removed = mgr.store.unquarantine(b, ch, null)
                    host.log("[unquarantine] $b (${ch.id}): " + if (removed.isEmpty()) "nothing quarantined" else "cleared ${removed.joinToString()}")
                }
                TASK_PROBE -> {
                    status("Checking root and Shizuku")
                    val b = com.botframework.manager.backend.AndroidBackends(host::recordRootProbe)
                        .resolve(cfg.backend, cfg.suPath)
                    host.log("[backend] using: ${b?.files?.label ?: "none"}")
                }
            }
        } finally {
            releaseWakeLock()
        }
    }

    /** Discover & Sync: finds bots for the saved token, saves the merged config, then installs releases. */
    private fun discoverAndSync(mgr: Manager) {
        status("Discovering bots")
        val result = try {
            mgr.discoverBots()
        } catch (e: ManagerException) {
            val msg = "Discovery failed: ${e.text}"
            host.log("[discover] $msg")
            host.lastDiscovery = msg
            toast(msg)
            return
        }
        if (result.added.isNotEmpty()) {
            val errors = host.saveConfig(result.config)
            if (errors.isNotEmpty()) {
                val msg = "Discovery found bots but the config was not saved: ${errors.joinToString("; ")}"
                host.log("[discover] $msg")
                host.lastDiscovery = msg
                toast(msg)
                return
            }
        }
        val summary = result.summary()
        host.lastDiscovery = summary
        toast(summary)
        // Sync with the saved config so new bots install right away.
        val cfg = host.config()
        if (cfg.bots.any { it.enabled && it.source == "release" }) {
            status("Syncing releases")
            host.manager(cfg).sync(null)
        }
    }

    private fun startPanel(cfg: ManagerConfig, bot: String): OverlayState =
        OverlayState.start(bot, cfg.bot(bot)?.targetLevel, SystemClock.elapsedRealtime())

    private fun overlayAllowed(): Boolean = host.overlayEnabled && Settings.canDrawOverlays(this)

    /** Publishes the panel state and shows it over the game when the user allows it. */
    private fun pushOverlay(state: OverlayState) {
        // After Stop, late stdout lines must not bring the panel back.
        if (host.cancel.get()) return
        host.setOverlay(state)
        if (overlayAllowed()) overlay.show(state) else overlay.hide()
    }

    private fun clearOverlay() {
        host.setOverlay(null)
        overlay.hide()
    }

    /** Applies the current toggle and permission to a running bot's panel. */
    private fun syncOverlay() {
        val s = host.activeOverlay
        if (s != null && overlayAllowed()) overlay.show(s) else overlay.hide()
    }

    private fun toast(s: String) {
        Handler(Looper.getMainLooper()).post { Toast.makeText(applicationContext, s, Toast.LENGTH_LONG).show() }
    }

    private fun status(s: String) {
        host.setBusy(true, s)
        updateNotification(s)
    }

    private fun stopIfIdle() {
        if (!host.scheduleEnabled && pending == 0) {
            tick?.cancel(false)
            tick = null
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
            stopSelf()
        }
    }

    private fun acquireWakeLock(timeoutMs: Long) {
        val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "BotManager:run").apply {
            setReferenceCounted(false)
            acquire(timeoutMs)
        }
    }

    private fun releaseWakeLock() {
        wakeLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
    }

    override fun onDestroy() {
        host.cancel.set(true)
        host.setOverlay(null)
        overlay.destroy()
        tick?.cancel(false)
        ticker.shutdownNow()
        worker.shutdown()
        releaseWakeLock()
        super.onDestroy()
    }

    private fun createChannel() {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CHANNEL, getString(R.string.channel_name), NotificationManager.IMPORTANCE_LOW))
    }

    private fun notification(text: String): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, BotService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        return NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(open)
            .addAction(0, getString(R.string.stop), stop)
            .build()
    }

    private fun startInForeground(text: String) {
        val type = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
        ServiceCompat.startForeground(this, NOTIFICATION_ID, notification(text), type)
    }

    private fun updateNotification(text: String) {
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, notification(text))
    }

    companion object {
        private const val CHANNEL = "runner"
        private const val NOTIFICATION_ID = 1
        const val ACTION_TASK = "com.botframework.manager.TASK"
        const val ACTION_STOP = "com.botframework.manager.STOP"
        const val ACTION_SCHEDULE_ON = "com.botframework.manager.SCHEDULE_ON"
        const val ACTION_SCHEDULE_OFF = "com.botframework.manager.SCHEDULE_OFF"
        /** Re-applies the floating panel toggle / permission to the bot running now. */
        const val ACTION_OVERLAY_SYNC = "com.botframework.manager.OVERLAY_SYNC"
        const val EXTRA_TASK = "task"
        const val EXTRA_BOT = "bot"
        const val EXTRA_CHANNEL = "channel"
        const val TASK_SYNC = "sync"
        const val TASK_RUN = "run"
        const val TASK_REPORT = "report"
        const val TASK_DRY_RUN = "dry_run"
        const val TASK_ROLLBACK = "rollback"
        const val TASK_UNQUARANTINE = "unquarantine"
        const val TASK_PROBE = "probe"
        /** Discover bots for the saved token, merge them into config.json, then sync. */
        const val TASK_DISCOVER = "discover"

        fun task(ctx: Context, task: String, bot: String? = null, channel: String? = null) {
            ContextCompat.startForegroundService(
                ctx,
                Intent(ctx, BotService::class.java).setAction(ACTION_TASK)
                    .putExtra(EXTRA_TASK, task).putExtra(EXTRA_BOT, bot).putExtra(EXTRA_CHANNEL, channel),
            )
        }

        fun action(ctx: Context, action: String) {
            ContextCompat.startForegroundService(ctx, Intent(ctx, BotService::class.java).setAction(action))
        }
    }
}
