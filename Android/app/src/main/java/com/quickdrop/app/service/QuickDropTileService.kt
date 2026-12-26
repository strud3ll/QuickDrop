package com.quickdrop.app.service

import android.content.ComponentName
import android.content.Context
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import com.quickdrop.app.data.LinkMode
import com.quickdrop.app.data.QuickDropPrefs
import com.quickdrop.app.data.QuickDropState

class QuickDropTileService : TileService() {

    companion object {
        fun requestTileUpdate(context: Context) {
            runCatching {
                requestListeningState(
                    context,
                    ComponentName(context, QuickDropTileService::class.java)
                )
            }
        }
    }

    override fun onStartListening() {
        super.onStartListening()
        refreshTile()
    }

    override fun onClick() {
        super.onClick()
        val prefs = QuickDropPrefs(this)
        val newPaused = !prefs.isSyncPaused
        QuickDropService.setPaused(this, newPaused)
        refreshTile()
    }

    private fun refreshTile() {
        val tile = qsTile ?: return
        val prefs = QuickDropPrefs(this)
        val mode = if (prefs.isSyncPaused) LinkMode.PAUSED else QuickDropState.linkMode.value

        tile.state = if (mode == LinkMode.PAUSED) Tile.STATE_INACTIVE else Tile.STATE_ACTIVE
        tile.label = "QuickDrop"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            tile.subtitle = when (mode) {
                LinkMode.WIFI -> "Wi-Fi"
                LinkMode.TAILSCALE -> "Tailscale"
                LinkMode.PAUSED -> "Пауза"
                LinkMode.SEARCHING -> "Поиск ПК..."
            }
        } else {
            tile.label = when (mode) {
                LinkMode.WIFI -> "QuickDrop • Wi-Fi"
                LinkMode.TAILSCALE -> "QuickDrop • Tailscale"
                LinkMode.PAUSED -> "QuickDrop • Пауза"
                LinkMode.SEARCHING -> "QuickDrop"
            }
        }
        tile.updateTile()
    }
}
