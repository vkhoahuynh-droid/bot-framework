package com.botframework.manager.app

import android.content.Context
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.hardware.input.InputManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import com.botframework.manager.core.OverlayIndicator
import com.botframework.manager.core.OverlayState

/**
 * Small see-through status panel drawn over the game while a bot runs: a pulsing light, the bot
 * and what it is doing, the level and the elapsed time. The window never takes touches or focus,
 * so the game (and the bot's input) behave as if it were not there.
 *
 * Callable from any thread; all window work happens on the main looper, and every WindowManager
 * call is guarded so a revoked overlay permission or an OEM quirk never crashes the service.
 */
class FloatingOverlay(
    context: Context,
    private val onTap: (() -> Unit)? = null,
) {
    private val ctx = context.applicationContext
    private val main = Handler(Looper.getMainLooper())
    private val wm = ctx.getSystemService(WindowManager::class.java)

    // Main-thread state.
    private var root: LinearLayout? = null
    private var dot: View? = null
    private var title: TextView? = null
    private var level: TextView? = null
    private var timer: TextView? = null
    private var added = false
    private var state: OverlayState? = null
    private var bright = true
    @Volatile private var destroyed = false

    private val tick = object : Runnable {
        override fun run() {
            val s = state ?: return
            if (!added || s.indicator == OverlayIndicator.IDLE) return
            timer?.text = OverlayState.formatElapsed(SystemClock.elapsedRealtime() - s.startedAtElapsedMs)
            bright = !bright
            dot?.animate()?.alpha(if (bright) 1f else DIM_ALPHA)?.setDuration(PULSE_MS - 100)?.start()
            main.postDelayed(this, PULSE_MS)
        }
    }

    /** Shows the panel (adding the window the first time) with [s]. */
    fun show(s: OverlayState) {
        if (destroyed) return
        main.post { if (!destroyed) apply(s) }
    }

    /** Removes the panel; [show] brings it back. */
    fun hide() {
        main.post { detach() }
    }

    /** Removes the panel for good (service teardown). */
    fun destroy() {
        destroyed = true
        main.post { detach() }
    }

    private fun apply(s: OverlayState) {
        if (root == null) build()
        state = s
        title?.text = "${s.bot} · ${s.action}"
        level?.text = s.formatLevel()
        level?.setTextColor(if (s.targetLevel != null) INFO else LEVEL_TEXT)
        timer?.text = OverlayState.formatElapsed(SystemClock.elapsedRealtime() - s.startedAtElapsedMs)
        (dot?.background as? GradientDrawable)?.setColor(
            when (s.indicator) {
                OverlayIndicator.RUNNING -> GOOD
                OverlayIndicator.WARNING -> WARN
                OverlayIndicator.IDLE -> NEUTRAL
            },
        )
        if (!added) {
            added = runCatching { wm.addView(root, params()) }.isSuccess
            if (!added) return
        }
        main.removeCallbacks(tick)
        if (s.indicator == OverlayIndicator.IDLE) {
            dot?.animate()?.cancel()
            dot?.alpha = 1f
            bright = true
        } else {
            main.postDelayed(tick, PULSE_MS)
        }
    }

    private fun detach() {
        main.removeCallbacks(tick)
        dot?.animate()?.cancel()
        val r = root
        if (added && r != null) runCatching { wm.removeView(r) }
        added = false
        state = null
        if (destroyed) {
            root = null; dot = null; title = null; level = null; timer = null
        }
    }

    private fun build() {
        dot = View(ctx).apply {
            background = GradientDrawable().apply { shape = GradientDrawable.OVAL; setColor(GOOD) }
        }
        title = TextView(ctx).apply {
            textSize = 13f
            setTextColor(Color.WHITE)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            isSingleLine = true
            ellipsize = TextUtils.TruncateAt.END
        }
        val line1 = LinearLayout(ctx).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(dot, LinearLayout.LayoutParams(dp(8), dp(8)).apply { marginEnd = dp(8) })
            addView(title, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        }
        level = TextView(ctx).apply {
            textSize = 12f
            setTextColor(LEVEL_TEXT)
            isSingleLine = true
            ellipsize = TextUtils.TruncateAt.END
        }
        timer = TextView(ctx).apply { textSize = 12f; setTextColor(Color.WHITE); typeface = Typeface.MONOSPACE; isSingleLine = true }
        val line2 = LinearLayout(ctx).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(16), dp(2), 0, 0)
            addView(level, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            addView(TextView(ctx).apply { text = "  ·  "; textSize = 12f; setTextColor(SEPARATOR) })
            addView(timer, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        }
        root = LinearLayout(ctx).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(12), dp(6), dp(12), dp(6))
            background = GradientDrawable().apply {
                cornerRadius = dp(14).toFloat()
                setColor(GLASS)
                setStroke(dp(1), GLASS_BORDER)
            }
            addView(line1, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
            addView(line2, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
            setOnClickListener { onTap?.invoke() }
            // Not part of any app UI: keep it out of accessibility focus so it never distracts.
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
    }

    private fun params() = WindowManager.LayoutParams(
        dp(PANEL_WIDTH_DP),
        dp(PANEL_HEIGHT_DP),
        WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
        WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
            WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
        PixelFormat.TRANSLUCENT,
    ).apply {
        gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL
        y = statusBarHeight() + dp(6)
        setTitle("Orbit status panel")
        // Android 12+ blocks touches that pass through another app's overlay unless the window is
        // at most this opaque; staying under it keeps taps on the game working under the panel.
        if (Build.VERSION.SDK_INT >= 31) {
            val max = runCatching { ctx.getSystemService(InputManager::class.java).maximumObscuringOpacityForTouch }.getOrDefault(0.8f)
            alpha = minOf(0.8f, max)
        }
    }

    private fun statusBarHeight(): Int {
        val res = ctx.resources
        val id = res.getIdentifier("status_bar_height", "dimen", "android")
        return if (id > 0) res.getDimensionPixelSize(id) else dp(24)
    }

    private fun dp(v: Int) = (v * ctx.resources.displayMetrics.density).toInt()

    private companion object {
        const val PANEL_WIDTH_DP = 250
        const val PANEL_HEIGHT_DP = 52
        const val PULSE_MS = 550L
        const val DIM_ALPHA = 0.25f
        /** Coinbase-style dark glass (MainActivity palette). */
        val GLASS = Color.parseColor("#B80A0B0D")
        val GLASS_BORDER = Color.parseColor("#66262930")
        val LEVEL_TEXT = Color.parseColor("#C9D1D9")
        val INFO = Color.parseColor("#578BFA")
        val SEPARATOR = Color.parseColor("#8A919E")
        val GOOD = Color.parseColor("#05B169")
        val WARN = Color.parseColor("#F7931A")
        val NEUTRAL = Color.parseColor("#8A919E")
    }
}
