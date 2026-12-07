package com.botframework.manager.core

/** Colour of the floating panel's light: green pulse, amber pulse, or steady grey. */
enum class OverlayIndicator { RUNNING, WARNING, IDLE }

/**
 * What the floating status panel shows for the bot that is running now. Built from the bot's
 * contract stdout events (see `protocols/bot-contract.md`); pure Kotlin so it is unit tested.
 * [startedAtElapsedMs] is on the `SystemClock.elapsedRealtime()` clock.
 */
data class OverlayState(
    val bot: String,
    val action: String,
    val levelLabel: String?,
    val levelsDone: Long,
    val targetLevel: Long?,
    val startedAtElapsedMs: Long,
    val indicator: OverlayIndicator,
) {
    /** The state after one contract event. Unknown events without a displayable field change nothing. */
    fun onEvent(event: Map<String, Any?>): OverlayState = when (event.str("event")) {
        "started" -> withLevel(event, increment = false).copy(action = "Playing", indicator = OverlayIndicator.RUNNING)
        "level_done" -> withLevel(event, increment = true).copy(action = "Playing", indicator = OverlayIndicator.RUNNING)
        "ad_closed" -> copy(action = "Closed ad", indicator = OverlayIndicator.RUNNING)
        "unknown_recorded" -> copy(action = action("Unknown", event.text("reason")), indicator = OverlayIndicator.WARNING)
        "stuck" -> copy(action = action("Stuck", event.text("stage") ?: event.text("reason")), indicator = OverlayIndicator.WARNING)
        "error" -> copy(action = action("Error", event.text("code")), indicator = OverlayIndicator.WARNING)
        "finished" -> copy(
            action = clip("Finished (${event.text("outcome") ?: "?"})", MAX_ACTION),
            indicator = OverlayIndicator.IDLE,
        )
        else -> (event.text("action") ?: event.text("status") ?: event.text("stage"))
            ?.let { copy(action = clip(it, MAX_ACTION)) } ?: this
    }

    /** `level` (count done) and `label` (in-game level number) when the event carries them. */
    private fun withLevel(event: Map<String, Any?>, increment: Boolean): OverlayState {
        val done = event.long("level")?.takeIf { it >= 0 } ?: if (increment) levelsDone + 1 else levelsDone
        val label = event.text("label")?.let { clip(it, MAX_LABEL) } ?: levelLabel
        return copy(levelsDone = done, levelLabel = label)
    }

    /** `Lv 42 / 50`, `Lv 42 (3 done)`, `Lv 42`, `3 done` or `Lv --`. */
    fun formatLevel(): String {
        val target = targetLevel?.takeIf { it > 0 }
        return when {
            levelLabel != null && target != null -> "Lv $levelLabel / $target"
            levelLabel != null && levelsDone > 0 -> "Lv $levelLabel ($levelsDone done)"
            levelLabel != null -> "Lv $levelLabel"
            levelsDone > 0 -> "$levelsDone done"
            else -> "Lv --"
        }
    }

    companion object {
        /** Longest action text shown (the panel is one line wide). */
        const val MAX_ACTION = 36
        /** Longest in-game level label shown. */
        const val MAX_LABEL = 24

        /** A fresh panel for [bot], before its first event. */
        fun start(bot: String, targetLevel: Long?, nowElapsedMs: Long) = OverlayState(
            bot = bot,
            action = "Starting",
            levelLabel = null,
            levelsDone = 0,
            targetLevel = targetLevel?.takeIf { it > 0 },
            startedAtElapsedMs = nowElapsedMs,
            indicator = OverlayIndicator.RUNNING,
        )

        /** `MM:SS` below an hour, `H:MM:SS` from an hour; negative values read as `00:00`. */
        fun formatElapsed(elapsedMs: Long): String {
            val total = maxOf(0L, elapsedMs) / 1000
            val h = total / 3600
            val m = (total % 3600) / 60
            val s = total % 60
            return if (h > 0) "%d:%02d:%02d".format(h, m, s) else "%02d:%02d".format(m, s)
        }

        private fun action(prefix: String, detail: String?): String =
            clip(if (detail != null) "$prefix: $detail" else prefix, MAX_ACTION)

        /** Bot-provided text on one line, at most [max] characters (an ellipsis marks a cut). */
        internal fun clip(s: String, max: Int): String {
            val one = s.replace(WHITESPACE, " ").trim()
            return if (one.length <= max) one else one.take(max - 1).trimEnd() + "…"
        }

        private val WHITESPACE = Regex("\\s+")

        /** A non-blank string field, or null. */
        private fun Map<String, Any?>.text(key: String): String? = str(key)?.trim()?.takeIf { it.isNotEmpty() }
    }
}
