package com.quickdrop.app.receiver

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import com.quickdrop.app.data.QuickDropPrefs
import com.quickdrop.app.service.QuickDropService

/**
 * Exported BroadcastReceiver for Samsung Modes & Routines (Bixby Routines) automation:
 *  - `com.quickdrop.ACTION_ENABLE_SYNC`
 *  - `com.quickdrop.ACTION_DISABLE_SYNC`
 */
class RoutinesReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            "com.quickdrop.ACTION_ENABLE_SYNC" -> {
                QuickDropService.setPaused(context, false)
            }
            "com.quickdrop.ACTION_DISABLE_SYNC" -> {
                QuickDropService.setPaused(context, true)
            }
            Intent.ACTION_BOOT_COMPLETED -> {
                val prefs = QuickDropPrefs(context)
                if (prefs.getPairedPc() != null && !prefs.isSyncPaused) {
                    QuickDropService.start(context)
                }
            }
        }
    }
}
