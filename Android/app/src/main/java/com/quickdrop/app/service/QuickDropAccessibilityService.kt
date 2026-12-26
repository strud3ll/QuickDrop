package com.quickdrop.app.service

import android.accessibilityservice.AccessibilityService
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.PixelFormat
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import com.quickdrop.app.data.QuickDropPrefs
import java.io.ByteArrayOutputStream

/**
 * Ultra-lightweight AccessibilityService enabling automatic Phone -> PC clipboard sync
 * on Android 10–16 / Samsung One UI.
 *
 * When a copy action happens in any app, briefly attaches a 1x1px invisible overlay window
 * to acquire clipboard read focus, reads ClipboardManager, removes the overlay immediately,
 * and pushes the content (with SHA-256 deduplication) to QuickDropService.
 */
class QuickDropAccessibilityService : AccessibilityService() {

    private val handler = Handler(Looper.getMainLooper())
    private var lastTriggerMs = 0L
    private var clipListener: ClipboardManager.OnPrimaryClipChangedListener? = null

    override fun onServiceConnected() {
        super.onServiceConnected()
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipListener = ClipboardManager.OnPrimaryClipChangedListener {
            scheduleClipboardCapture()
        }
        cm.addPrimaryClipChangedListener(clipListener)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event == null) return
        if (!QuickDropPrefs(this).autoClipboard || QuickDropPrefs(this).isSyncPaused) return

        val shouldCheck = when (event.eventType) {
            AccessibilityEvent.TYPE_VIEW_CLICKED -> {
                val txt = (event.text?.joinToString(" ") ?: "") + " " + (event.contentDescription ?: "")
                val lower = txt.lowercase()
                lower.contains("копир") || lower.contains("copy") || lower.contains("вырез") || lower.contains("cut")
            }
            AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED -> {
                val txt = event.text?.joinToString(" ")?.lowercase() ?: ""
                txt.contains("скопир") || txt.contains("буфер") || txt.contains("copied") || txt.contains("clipboard")
            }
            else -> false
        }

        if (shouldCheck) {
            scheduleClipboardCapture()
        }
    }

    override fun onInterrupt() {}

    override fun onDestroy() {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipListener?.let { cm.removePrimaryClipChangedListener(it) }
        super.onDestroy()
    }

    private fun scheduleClipboardCapture() {
        val now = System.currentTimeMillis()
        if (now - lastTriggerMs < 350L) return
        lastTriggerMs = now

        handler.postDelayed({
            captureClipboardWithInvisibleFocusWindow()
        }, 120L)
    }

    private fun captureClipboardWithInvisibleFocusWindow() {
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        val params = WindowManager.LayoutParams(
            1,
            1,
            WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
                WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH,
            PixelFormat.TRANSLUCENT
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            alpha = 0f
        }

        val focusView = View(this)
        val added = runCatching {
            wm.addView(focusView, params)
            true
        }.getOrDefault(false)

        handler.postDelayed({
            runCatching { readAndForwardClipboard() }
            if (added) {
                runCatching { wm.removeViewImmediate(focusView) }
            }
        }, 65L)
    }

    private fun readAndForwardClipboard() {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val clip = cm.primaryClip ?: return
        if (clip.itemCount == 0) return

        val item = clip.getItemAt(0)
        val uri = item.uri
        if (uri != null) {
            val mime = contentResolver.getType(uri) ?: ""
            if (mime.startsWith("image/")) {
                contentResolver.openInputStream(uri)?.use { stream ->
                    val bmp = BitmapFactory.decodeStream(stream) ?: return
                    val out = ByteArrayOutputStream()
                    bmp.compress(Bitmap.CompressFormat.PNG, 100, out)
                    QuickDropService.sendClipboardImageToPc(this, out.toByteArray())
                }
                return
            }
        }

        val text = item.coerceToText(this)?.toString()
        if (!text.isNullOrEmpty()) {
            QuickDropService.sendClipboardTextToPc(this, text)
        }
    }
}
