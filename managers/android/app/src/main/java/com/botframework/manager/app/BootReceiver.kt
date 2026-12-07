package com.botframework.manager.app

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.core.content.ContextCompat

/** Resumes the scheduler after a reboot or an app update, if the user had it on. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        if (!Host.get(context).scheduleEnabled) return
        runCatching {
            ContextCompat.startForegroundService(context, Intent(context, BotService::class.java).setAction(BotService.ACTION_SCHEDULE_ON))
        }
    }
}
