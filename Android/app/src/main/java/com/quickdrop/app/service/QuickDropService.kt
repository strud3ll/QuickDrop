package com.quickdrop.app.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.database.ContentObserver
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.provider.MediaStore
import android.util.Base64
import androidx.core.app.NotificationCompat
import androidx.core.content.FileProvider
import com.quickdrop.app.R
import com.quickdrop.app.data.LinkMode
import com.quickdrop.app.data.QuickDropPrefs
import com.quickdrop.app.data.QuickDropState
import com.quickdrop.app.network.DiscoveredPc
import com.quickdrop.app.network.DownloadedFile
import com.quickdrop.app.network.FileTransferManager
import com.quickdrop.app.network.PcDiscovery
import com.quickdrop.app.network.TurboHotspotSession
import com.quickdrop.app.network.WifiBypassNetwork
import com.quickdrop.app.ui.MainActivity
import java.io.ByteArrayOutputStream
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.security.MessageDigest
import java.util.Collections

class QuickDropService : Service() {

    companion object {
        private const val CHANNEL_SYNC_LEGACY_1 = "quickdrop_sync"
        private const val CHANNEL_SYNC_LEGACY_2 = "quickdrop_sync_min"
        const val CHANNEL_SILENT_SERVICE = "quickdrop_silent_service"
        const val CHANNEL_RECEIVED_FILES = "quickdrop_received_files"
        const val NOTIF_ID_SYNC = 1001
        const val ACTION_START = "com.quickdrop.service.START"
        const val ACTION_TOGGLE_PAUSE = "com.quickdrop.service.TOGGLE_PAUSE"
        const val ACTION_SET_PAUSED = "com.quickdrop.service.SET_PAUSED"
        const val EXTRA_PAUSED = "paused"

        @Volatile
        private var instance: QuickDropService? = null

        fun start(context: Context) {
            val intent = Intent(context, QuickDropService::class.java).setAction(ACTION_START)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun setPaused(context: Context, paused: Boolean) {
            QuickDropPrefs(context).isSyncPaused = paused
            val intent = Intent(context, QuickDropService::class.java)
                .setAction(ACTION_SET_PAUSED)
                .putExtra(EXTRA_PAUSED, paused)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun sendClipboardTextToPc(context: Context, text: String) {
            if (!QuickDropPrefs(context).autoClipboard) return
            val hash = sha256Hex(text.toByteArray(Charsets.UTF_8))
            if (hash == QuickDropState.lastRemoteClipHash || hash == QuickDropState.lastSentClipHash) return
            QuickDropState.lastSentClipHash = hash

            val payload = JSONObject().apply {
                put("type", "clipboard_text")
                put("text", text)
                put("hash", hash)
                put("ts", System.currentTimeMillis())
            }.toString()

            instance?.sendWsMessage(payload)
        }

        fun sendClipboardImageToPc(context: Context, pngBytes: ByteArray) {
            if (!QuickDropPrefs(context).autoClipboard) return
            if (pngBytes.size > 10 * 1024 * 1024) return
            val hash = sha256Hex(pngBytes)
            if (hash == QuickDropState.lastRemoteClipHash || hash == QuickDropState.lastSentClipHash) return
            QuickDropState.lastSentClipHash = hash

            val b64 = Base64.encodeToString(pngBytes, Base64.NO_WRAP)
            val payload = JSONObject().apply {
                put("type", "clipboard_image")
                put("mime", "image/png")
                put("data_base64", b64)
                put("hash", hash)
                put("ts", System.currentTimeMillis())
            }.toString()

            instance?.sendWsMessage(payload)
        }

        fun sha256Hex(bytes: ByteArray): String {
            val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
            return digest.joinToString("") { "%02x".format(it) }
        }
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private lateinit var prefs: QuickDropPrefs
    private lateinit var wifiBypass: WifiBypassNetwork

    @Volatile
    private var activeWs: WebSocket? = null

    @Volatile
    private var activePc: DiscoveredPc? = null

    @Volatile
    private var activeTurboSession: TurboHotspotSession? = null

    private val processedOfferIds: MutableSet<String> = Collections.synchronizedSet( linkedSetOf() )

    private var connectionLoopJob: Job? = null
    private var screenshotObserver: ContentObserver? = null

    @Volatile
    private var lastProcessedScreenshotId: Long = -1L

    override fun onCreate() {
        super.onCreate()
        instance = this
        prefs = QuickDropPrefs(this)
        QuickDropState.loadHistory(this)
        wifiBypass = WifiBypassNetwork(this)
        wifiBypass.startMonitoring()
        createNotificationChannels()
        registerScreenshotObserver()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_TOGGLE_PAUSE -> {
                prefs.isSyncPaused = !prefs.isSyncPaused
            }
            ACTION_SET_PAUSED -> {
                prefs.isSyncPaused = intent.getBooleanExtra(EXTRA_PAUSED, false)
            }
        }

        val notif = buildSilentServiceNotification()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIF_ID_SYNC,
                notif,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
            )
        } else {
            startForeground(NOTIF_ID_SYNC, notif)
        }

        if (prefs.isSyncPaused) {
            disconnectWs()
            QuickDropState.setLinkMode(LinkMode.PAUSED)
            QuickDropTileService.requestTileUpdate(this)
        } else {
            ensureConnectionLoop()
        }

        return START_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        instance = null
        screenshotObserver?.let { runCatching { contentResolver.unregisterContentObserver(it) } }
        screenshotObserver = null
        disconnectWs()
        connectionLoopJob?.cancel()
        wifiBypass.stopMonitoring()
        scope.cancel()
        super.onDestroy()
    }

    private fun registerScreenshotObserver() {
        val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
            override fun onChange(selfChange: Boolean, uri: Uri?) {
                if (!prefs.autoClipboard || prefs.isSyncPaused || activeWs == null) return
                scope.launch {
                    delay(420L) // Wait for Samsung MediaStore to finish flushing the screenshot
                    checkAndSendLatestScreenshot()
                }
            }
        }
        screenshotObserver = observer
        runCatching {
            contentResolver.registerContentObserver(
                MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
                true,
                observer
            )
        }
    }

    private fun checkAndSendLatestScreenshot() {
        val projection = arrayOf(
            MediaStore.Images.Media._ID,
            MediaStore.Images.Media.DISPLAY_NAME,
            MediaStore.Images.Media.RELATIVE_PATH,
            MediaStore.Images.Media.DATE_ADDED,
            MediaStore.Images.Media.IS_PENDING
        )
        val sortOrder = "${MediaStore.Images.Media.DATE_ADDED} DESC"
        runCatching {
            contentResolver.query(
                MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
                projection,
                null,
                null,
                sortOrder
            )?.use { cursor ->
                if (!cursor.moveToFirst()) return@use
                val id = cursor.getLong(cursor.getColumnIndexOrThrow(MediaStore.Images.Media._ID))
                if (id == lastProcessedScreenshotId) return@use

                val isPending = cursor.getInt(cursor.getColumnIndexOrThrow(MediaStore.Images.Media.IS_PENDING))
                if (isPending != 0) return@use

                val dateAddedSec = cursor.getLong(cursor.getColumnIndexOrThrow(MediaStore.Images.Media.DATE_ADDED))
                val nowSec = System.currentTimeMillis() / 1000L
                if (nowSec - dateAddedSec > 20L) return@use

                val name = cursor.getString(cursor.getColumnIndexOrThrow(MediaStore.Images.Media.DISPLAY_NAME)) ?: ""
                val relPath = cursor.getString(cursor.getColumnIndexOrThrow(MediaStore.Images.Media.RELATIVE_PATH)) ?: ""
                val combined = "$relPath $name".lowercase()
                val isScreenshot = combined.contains("screenshot") || combined.contains("скриншот")
                if (!isScreenshot) return@use

                lastProcessedScreenshotId = id
                val imgUri = Uri.withAppendedPath(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, id.toString())
                contentResolver.openInputStream(imgUri)?.use { input ->
                    val rawBytes = input.readBytes()
                    // Ensure PNG format for PC clipboard compatibility (convert JPEG/WebP if needed)
                    val pngBytes = if (rawBytes.size >= 4 &&
                        rawBytes[0] == 0x89.toByte() &&
                        rawBytes[1] == 'P'.code.toByte() &&
                        rawBytes[2] == 'N'.code.toByte() &&
                        rawBytes[3] == 'G'.code.toByte() &&
                        rawBytes.size <= 8 * 1024 * 1024
                    ) {
                        rawBytes
                    } else {
                        val bmp = BitmapFactory.decodeByteArray(rawBytes, 0, rawBytes.size) ?: return@use
                        val out = ByteArrayOutputStream()
                        bmp.compress(Bitmap.CompressFormat.PNG, 100, out)
                        bmp.recycle()
                        out.toByteArray()
                    }
                    sendClipboardImageToPc(this@QuickDropService, pngBytes)
                }
            }
        }
    }

    fun sendWsMessage(text: String): Boolean {
        return activeWs?.send(text) == true
    }

    private fun disconnectWs() {
        activeWs?.close(1000, "paused")
        activeWs = null
        activePc = null
    }

    private fun ensureConnectionLoop() {
        if (connectionLoopJob?.isActive == true) return
        connectionLoopJob = scope.launch {
            while (isActive) {
                if (prefs.isSyncPaused) {
                    disconnectWs()
                    QuickDropState.setLinkMode(LinkMode.PAUSED)
                    delay(2000)
                    continue
                }

                val paired = prefs.getPairedPc()
                if (paired == null) {
                    QuickDropState.setLinkMode(LinkMode.SEARCHING)
                    delay(3000)
                    continue
                }

                if (activeWs == null) {
                    QuickDropState.setLinkMode(LinkMode.SEARCHING)
                    QuickDropTileService.requestTileUpdate(this@QuickDropService)

                    val resolved = PcDiscovery.resolvePairedPc(this@QuickDropService, wifiBypass, paired)
                    if (resolved != null) {
                        connectWebSocket(resolved, paired.authToken)
                    }
                } else if (activePc?.viaTailscale == true) {
                    // Auto-upgrade from Tailscale back to direct Wi-Fi LAN whenever home Wi-Fi is reachable
                    val directLan = PcDiscovery.tryDirectLanOnly(this@QuickDropService, wifiBypass, paired)
                    if (directLan != null) {
                        disconnectWs()
                        connectWebSocket(directLan, paired.authToken)
                    }
                }
                delay(4500)
            }
        }
    }

    private fun connectWebSocket(pc: DiscoveredPc, token: String) {
        val transport = if (pc.viaTailscale) "tailscale" else "wifi"
        val client = wifiBypass.createHttpClient(useWifiBypass = !pc.viaTailscale)
        val url = "ws://${pc.host}:${pc.port}/ws?token=$token&transport=$transport"
        val req = Request.Builder().url(url).build()

        activePc = pc
        activeWs = client.newWebSocket(req, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                val mode = if (pc.viaTailscale) LinkMode.TAILSCALE else LinkMode.WIFI
                QuickDropState.setLinkMode(mode, pc.host)
                QuickDropTileService.requestTileUpdate(this@QuickDropService)
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                handleIncomingWsMessage(text, pc, token)
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                if (activeWs === webSocket) {
                    activeWs = null
                    QuickDropState.setLinkMode(if (prefs.isSyncPaused) LinkMode.PAUSED else LinkMode.SEARCHING)
                    QuickDropTileService.requestTileUpdate(this@QuickDropService)
                }
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                if (activeWs === webSocket) {
                    activeWs = null
                    QuickDropState.setLinkMode(if (prefs.isSyncPaused) LinkMode.PAUSED else LinkMode.SEARCHING)
                    QuickDropTileService.requestTileUpdate(this@QuickDropService)
                }
            }
        })
    }

    private fun handleIncomingWsMessage(raw: String, pc: DiscoveredPc, token: String) {
        val json = runCatching { JSONObject(raw) }.getOrNull() ?: return
        when (json.optString("type")) {
            "clipboard_text" -> {
                if (!prefs.autoClipboard) return
                val text = json.optString("text")
                val hash = json.optString("hash").ifBlank { sha256Hex(text.toByteArray()) }
                if (text.isEmpty() || hash == QuickDropState.lastSentClipHash) return
                QuickDropState.lastRemoteClipHash = hash

                scope.launch(Dispatchers.Main) {
                    val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    cm.setPrimaryClip(ClipData.newPlainText("QuickDrop", text))
                }
            }

            "clipboard_image" -> {
                if (!prefs.autoClipboard) return
                val b64 = json.optString("data_base64")
                val hash = json.optString("hash")
                if (b64.isEmpty() || hash == QuickDropState.lastSentClipHash) return
                val bytes = runCatching { Base64.decode(b64, Base64.DEFAULT) }.getOrNull() ?: return
                QuickDropState.lastRemoteClipHash = hash.ifBlank { sha256Hex(bytes) }

                val dir = File(cacheDir, "clipboard").apply { mkdirs() }
                val imgFile = File(dir, "clip_latest.png")
                imgFile.writeBytes(bytes)
                val uri = FileProvider.getUriForFile(this, "com.quickdrop.app.fileprovider", imgFile)

                scope.launch(Dispatchers.Main) {
                    val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    cm.setPrimaryClip(ClipData.newUri(contentResolver, "QuickDrop Image", uri))
                }
            }

            "TURBO_HOTSPOT_READY" -> {
                if (!prefs.autoHotspot) return
                val ssid = json.optString("ssid")
                val password = json.optString("password")
                val hostIp = json.optString("hostIp", "192.168.137.1")
                val port = json.optInt("port", pc.port)
                val band = json.optString("band", "5GHz")
                if (ssid.isBlank() || password.isBlank()) return

                scope.launch {
                    FileTransferManager.appendTurboLog(
                        this@QuickDropService,
                        "Received TURBO_HOTSPOT_READY (SSID=$ssid, band=$band, ip=$hostIp:$port). Connecting (20s timeout)..."
                    )
                    activeTurboSession?.release()
                    val session = wifiBypass.connectToTurboHotspot(
                        ssid = ssid,
                        password = password,
                        hostIp = hostIp,
                        port = port,
                        band = band,
                        timeoutMs = 20_000L
                    )
                    if (session == null) {
                        FileTransferManager.appendTurboLog(
                            this@QuickDropService,
                            "WifiNetworkSpecifier returned null/timeout -> waiting for PC Wi-Fi fallback."
                        )
                        return@launch
                    }

                    activeTurboSession = session
                    sendWsMessage(JSONObject().put("type", "TURBO_HOTSPOT_CONNECTED").toString())

                    val turboHttp = wifiBypass.createHttpClientForNetwork(session.network, longTransfer = true)
                    try {
                        // Confirm TURBO_HOTSPOT_CONNECTED directly over hotspot TCP & fetch staged offers
                        val offersJson = runCatching {
                            val req = Request.Builder()
                                .url("http://${session.hostIp}:${session.port}/api/hotspot/connected")
                                .header("X-QuickDrop-Token", token)
                                .post("".toRequestBody(null))
                                .build()
                            turboHttp.newCall(req).execute().use { resp ->
                                if (!resp.isSuccessful) null else JSONObject(resp.body?.string() ?: "{}")
                            }
                        }.getOrNull()

                        val offersArr = offersJson?.optJSONArray("offers")
                        if (offersArr != null && offersArr.length() > 0) {
                            FileTransferManager.appendTurboLog(
                                this@QuickDropService,
                                "TURBO_HOTSPOT_CONNECTED! Downloading ${offersArr.length()} file(s) over ${session.routeLabel}..."
                            )
                            for (i in 0 until offersArr.length()) {
                                val offer = offersArr.getJSONObject(i)
                                val fid = offer.optString("id")
                                val fname = offer.optString("name", "file")
                                if (fid.isBlank() || !processedOfferIds.add(fid)) continue

                                val res = FileTransferManager.downloadFileFromPc(
                                    context = this@QuickDropService,
                                    wifiBypass = wifiBypass,
                                    pc = pc,
                                    token = token,
                                    fileId = fid,
                                    fileName = fname,
                                    turboSession = session
                                )
                                res.onSuccess { downloaded ->
                                    notifyFileReceived(downloaded)
                                }
                            }
                        }
                    } finally {
                        runCatching {
                            val stopReq = Request.Builder()
                                .url("http://${session.hostIp}:${session.port}/api/hotspot/stop")
                                .header("X-QuickDrop-Token", token)
                                .post("".toRequestBody(null))
                                .build()
                            turboHttp.newCall(stopReq).execute().close()
                        }
                        sendWsMessage(JSONObject().put("type", "turbo_done").toString())
                        session.release()
                        if (activeTurboSession === session) {
                            activeTurboSession = null
                        }
                        FileTransferManager.appendTurboLog(
                            this@QuickDropService,
                            "Turbo session released -> returning to home Wi-Fi."
                        )
                    }
                }
            }

            "file_offer" -> {
                val id = json.optString("id")
                val name = json.optString("name", "file")
                val hasTurbo = !json.isNull("turbo_host") && json.optString("turbo_host").isNotBlank()
                if (id.isBlank() || !processedOfferIds.add(id)) return
                scope.launch {
                    val session = if (hasTurbo) activeTurboSession else null
                    try {
                        val res = FileTransferManager.downloadFileFromPc(
                            context = this@QuickDropService,
                            wifiBypass = wifiBypass,
                            pc = pc,
                            token = token,
                            fileId = id,
                            fileName = name,
                            turboSession = session
                        )
                        res.onSuccess { downloaded ->
                            notifyFileReceived(downloaded)
                            val ack = JSONObject().apply {
                                put("type", "file_received")
                                put("id", id)
                                put("name", downloaded.fileName)
                            }.toString()
                            sendWsMessage(ack)
                        }.onFailure { err ->
                            val reason = err.message ?: "Ошибка сохранения"
                            val errEvt = JSONObject().apply {
                                put("type", "file_error")
                                put("name", name)
                                put("error", reason)
                            }.toString()
                            sendWsMessage(errEvt)
                        }
                    } finally {
                        if (session != null) {
                            session.release()
                            if (activeTurboSession === session) {
                                activeTurboSession = null
                            }
                            sendWsMessage(JSONObject().put("type", "turbo_done").toString())
                        }
                    }
                }
            }
        }
    }

    private fun createNotificationChannels() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(NotificationManager::class.java)
            runCatching { nm.deleteNotificationChannel(CHANNEL_SYNC_LEGACY_1) }
            runCatching { nm.deleteNotificationChannel(CHANNEL_SYNC_LEGACY_2) }

            val silentServiceChannel = NotificationChannel(
                CHANNEL_SILENT_SERVICE,
                "Фоновый сервис QuickDrop",
                NotificationManager.IMPORTANCE_MIN
            ).apply {
                setShowBadge(false)
                setSound(null, null)
                enableVibration(false)
                enableLights(false)
            }
            val fileChannel = NotificationChannel(
                CHANNEL_RECEIVED_FILES,
                "Полученные файлы",
                NotificationManager.IMPORTANCE_HIGH
            ).apply {
                description = "Уведомления о файлах, полученных с ПК через QuickDrop"
                enableVibration(true)
            }
            nm.createNotificationChannel(silentServiceChannel)
            nm.createNotificationChannel(fileChannel)
        }
    }

    /** Static minimal notification required by Android ForegroundService; never updated on state changes. */
    private fun buildSilentServiceNotification(): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        return NotificationCompat.Builder(this, CHANNEL_SILENT_SERVICE)
            .setSmallIcon(R.drawable.ic_quickdrop_tile)
            .setContentTitle("QuickDrop")
            .setOngoing(true)
            .setSilent(true)
            .setOnlyAlertOnce(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .setShowWhen(false)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(openIntent)
            .build()
    }

    private fun formatFileSize(bytes: Long): String {
        val ru = java.util.Locale.forLanguageTag("ru")
        return when {
            bytes >= 1024L * 1024L -> {
                val mb = bytes / (1024.0 * 1024.0)
                if (mb >= 10.0) String.format(ru, "%.1f МБ", mb) else String.format(ru, "%.2f МБ", mb)
            }
            bytes >= 1024L -> String.format(ru, "%.0f КБ", bytes / 1024.0)
            else -> "$bytes Б"
        }
    }

    private fun notifyFileReceived(downloaded: DownloadedFile) {
        val nm = getSystemService(NotificationManager::class.java)
        val reqCode = (System.currentTimeMillis() and 0x7FFF).toInt() + 2000

        val viewIntent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(downloaded.uri, downloaded.mimeType)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val openChooser = Intent.createChooser(viewIntent, downloaded.fileName).apply {
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val openPending = PendingIntent.getActivity(
            this,
            reqCode,
            openChooser,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val shareIntent = Intent(Intent.ACTION_SEND).apply {
            type = downloaded.mimeType
            putExtra(Intent.EXTRA_STREAM, downloaded.uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val shareChooser = Intent.createChooser(shareIntent, "Поделиться").apply {
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val sharePending = PendingIntent.getActivity(
            this,
            reqCode + 10000,
            shareChooser,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val sizeLabel = formatFileSize(downloaded.sizeBytes)
        val notif = NotificationCompat.Builder(this, CHANNEL_RECEIVED_FILES)
            .setSmallIcon(R.drawable.ic_quickdrop_tile)
            .setContentTitle("Файл получен с ПК")
            .setContentText("${downloaded.fileName} ($sizeLabel)")
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setDefaults(NotificationCompat.DEFAULT_ALL)
            .setContentIntent(openPending)
            .addAction(0, "Поделиться", sharePending)
            .setAutoCancel(true)
            .build()
        nm.notify(reqCode, notif)
    }
}
