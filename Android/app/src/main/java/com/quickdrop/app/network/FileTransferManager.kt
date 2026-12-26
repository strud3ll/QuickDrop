package com.quickdrop.app.network

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import com.quickdrop.app.data.HistoryItem
import com.quickdrop.app.data.QuickDropPrefs
import com.quickdrop.app.data.QuickDropState
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.MediaType
import okhttp3.MediaType.Companion.toMediaTypeOrNull
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okio.BufferedSink
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.File
import java.net.URLEncoder
import java.util.Locale
import kotlin.math.max

data class TransferProgress(
    val currentFileIndex: Int,
    val totalFiles: Int,
    val currentFileName: String,
    val bytesSent: Long,
    val totalBytes: Long,
    val speedMbps: Double
)

data class DownloadedFile(
    val fileName: String,
    val uri: Uri,
    val mimeType: String,
    val sizeBytes: Long
)

object FileTransferManager {
    private const val CHUNK_SIZE = 1024 * 1024 // 1 MB raw streaming buffer
    const val TURBO_THRESHOLD_BYTES = 100L * 1024L * 1024L // 100 MB
    private const val UI_THROTTLE_NS = 350_000_000L // Update UI at most ~3 times/sec
    private val ruLocale = Locale.forLanguageTag("ru")

    private fun formatSizeMb(bytes: Long): String {
        val mb = bytes / (1024.0 * 1024.0)
        return if (mb >= 10.0) {
            String.format(ruLocale, "%.1f МБ", mb)
        } else {
            String.format(ruLocale, "%.2f МБ", mb)
        }
    }

    private fun formatSpeed(mbps: Double): String = String.format(ruLocale, "%.1f МБ/с", mbps)

    private fun appendSpeedLog(context: Context, direction: String, name: String, bytes: Long, speedMbps: Double, route: String) {
        runCatching {
            val logFile = File(context.cacheDir, "transfer.log")
            val line = "[${System.currentTimeMillis() / 1000}] $direction | $name | ${formatSizeMb(bytes)} | ${formatSpeed(speedMbps)} | $route\n"
            logFile.appendText(line)
        }
    }

    fun appendTurboLog(context: Context, message: String) {
        runCatching {
            val logFile = File(context.cacheDir, "turbo_hotspot.log")
            logFile.appendText("[${System.currentTimeMillis() / 1000}] $message\n")
        }
    }

    private fun queryFileMeta(context: Context, uri: Uri): Triple<String, Long, Long> {
        var name = "file_${System.currentTimeMillis()}"
        var size = -1L
        var modifiedMs = System.currentTimeMillis()
        context.contentResolver.query(uri, null, null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) {
                val nameIdx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (nameIdx >= 0) {
                    cursor.getString(nameIdx)?.takeIf { it.isNotBlank() }?.let { name = it }
                }
                val sizeIdx = cursor.getColumnIndex(OpenableColumns.SIZE)
                if (sizeIdx >= 0 && !cursor.isNull(sizeIdx)) {
                    size = cursor.getLong(sizeIdx)
                }
                val modIdx = cursor.getColumnIndex(MediaStore.MediaColumns.DATE_MODIFIED)
                if (modIdx >= 0 && !cursor.isNull(modIdx)) {
                    val sec = cursor.getLong(modIdx)
                    if (sec > 0) modifiedMs = sec * 1000L
                }
            }
        }
        return Triple(name, size, modifiedMs)
    }

    /**
     * High-speed raw binary streaming upload (1 MB BufferedInputStream + 4 MB TCP buffers + TCP_NODELAY)
     * directly over physical Wi-Fi LAN bypass (or Tailscale only if LAN is unreachable).
     */
    suspend fun uploadFiles(
        context: Context,
        wifiBypass: WifiBypassNetwork,
        uris: List<Uri>,
        onProgress: (TransferProgress) -> Unit
    ): Result<Int> = withContext(Dispatchers.IO) {
        runCatching {
            val prefs = QuickDropPrefs(context)
            val paired = prefs.getPairedPc() ?: error("ПК ещё не привязан. Откройте QuickDrop и введите PIN.")
            val pc = PcDiscovery.resolvePairedPc(context, wifiBypass, paired)
                ?: error("ПК «${paired.pcName}» не найден в Wi-Fi или Tailscale.")

            val baseClient = wifiBypass.createHttpClient(
                useWifiBypass = !pc.viaTailscale,
                longTransfer = true,
                connectTimeoutMs = if (pc.viaTailscale) 4000L else 1500L
            )

            // Check total queue size: if > 100 MB and Auto-Hotspot enabled, activate 5 GHz Turbo-Hotspot
            val metas = uris.map { queryFileMeta(context, it) }
            val totalQueueBytes = metas.sumOf { if (it.second > 0) it.second else 0L }

            var turboSession: TurboHotspotSession? = null
            var hotspotStartedOnPc = false
            if (prefs.autoHotspot && !pc.viaTailscale && totalQueueBytes > TURBO_THRESHOLD_BYTES) {
                appendTurboLog(context, "Upload queue ${formatSizeMb(totalQueueBytes)} > 100 MB -> requesting PC Turbo-Hotspot...")
                runCatching {
                    val startReq = Request.Builder()
                        .url("http://${pc.host}:${pc.port}/api/hotspot/start")
                        .header("X-QuickDrop-Token", paired.authToken)
                        .post("".toRequestBody(null))
                        .build()
                    baseClient.newCall(startReq).execute().use { resp ->
                        if (resp.isSuccessful) {
                            val json = JSONObject(resp.body?.string() ?: "{}")
                            if (json.optBoolean("active", false)) {
                                hotspotStartedOnPc = true
                                val ssid = json.optString("ssid")
                                val pass = json.optString("password")
                                val hostIp = json.optString("hostIp", "192.168.137.1")
                                val port = json.optInt("port", pc.port)
                                val band = json.optString("band", "5GHz")
                                if (ssid.isNotBlank() && pass.isNotBlank()) {
                                    appendTurboLog(context, "PC hotspot active (SSID=$ssid, band=$band, ip=$hostIp:$port). Connecting (20s timeout)...")
                                    turboSession = wifiBypass.connectToTurboHotspot(
                                        ssid = ssid,
                                        password = pass,
                                        hostIp = hostIp,
                                        port = port,
                                        band = band,
                                        timeoutMs = 20_000L
                                    )
                                }
                            } else {
                                appendTurboLog(context, "PC hotspot unavailable -> fallback to home Wi-Fi.")
                            }
                        }
                    }
                }.onFailure { err ->
                    appendTurboLog(context, "Error requesting PC hotspot (${err.message}) -> fallback to home Wi-Fi.")
                }
            }

            val turboClient = turboSession?.let { sess ->
                val c = wifiBypass.createHttpClientForNetwork(sess.network, longTransfer = true)
                val connectedOk = runCatching {
                    val connReq = Request.Builder()
                        .url("http://${sess.hostIp}:${sess.port}/api/hotspot/connected")
                        .header("X-QuickDrop-Token", paired.authToken)
                        .post("".toRequestBody(null))
                        .build()
                    c.newCall(connReq).execute().use { it.isSuccessful }
                }.getOrDefault(false)

                if (connectedOk) {
                    appendTurboLog(context, "TURBO_HOTSPOT_CONNECTED handshake succeeded over ${sess.routeLabel}!")
                    c
                } else {
                    appendTurboLog(context, "Hotspot TCP reachability check failed -> releasing and falling back to home Wi-Fi.")
                    sess.release()
                    turboSession = null
                    null
                }
            }

            val activeHost = turboSession?.hostIp ?: pc.host
            val activePort = turboSession?.port ?: pc.port
            val route = when {
                turboSession != null -> turboSession!!.routeLabel
                pc.viaTailscale -> "Tailscale"
                else -> "Wi-Fi"
            }
            val client = turboClient ?: baseClient

            var sentCount = 0
            try {
            uris.forEachIndexed { index, uri ->
                val (name, size, modifiedMs) = metas[index]
                val mime = context.contentResolver.getType(uri) ?: "application/octet-stream"
                val encodedName = URLEncoder.encode(name, "UTF-8").replace("+", "%20")

                var finalBytes = 0L
                var finalSpeed = 0.0
                val startTime = System.nanoTime()

                val body = object : RequestBody() {
                    override fun contentType(): MediaType? = mime.toMediaTypeOrNull()
                    override fun contentLength(): Long = size

                    override fun writeTo(sink: BufferedSink) {
                        val rawStream = context.contentResolver.openInputStream(uri)
                            ?: error("Не удалось открыть файл $name")
                        BufferedInputStream(rawStream, CHUNK_SIZE).use { input ->
                            val buffer = ByteArray(CHUNK_SIZE)
                            var totalRead = 0L
                            var lastUi = 0L
                            while (true) {
                                val read = input.read(buffer)
                                if (read == -1) break
                                sink.write(buffer, 0, read)
                                totalRead += read
                                val now = System.nanoTime()
                                if (now - lastUi >= UI_THROTTLE_NS) {
                                    lastUi = now
                                    val elapsedSec = max(0.001, (now - startTime) / 1_000_000_000.0)
                                    val speedMb = (totalRead / (1024.0 * 1024.0)) / elapsedSec
                                    onProgress(
                                        TransferProgress(
                                            currentFileIndex = index + 1,
                                            totalFiles = uris.size,
                                            currentFileName = name,
                                            bytesSent = totalRead,
                                            totalBytes = max(size, totalRead),
                                            speedMbps = speedMb
                                        )
                                    )
                                }
                            }
                            sink.flush()
                            val elapsedSec = max(0.001, (System.nanoTime() - startTime) / 1_000_000_000.0)
                            val speedMb = (totalRead / (1024.0 * 1024.0)) / elapsedSec
                            finalBytes = totalRead
                            finalSpeed = speedMb
                            onProgress(
                                TransferProgress(
                                    currentFileIndex = index + 1,
                                    totalFiles = uris.size,
                                    currentFileName = name,
                                    bytesSent = totalRead,
                                    totalBytes = max(size, totalRead),
                                    speedMbps = speedMb
                                )
                            )
                        }
                    }
                }

                val req = Request.Builder()
                    .url("http://$activeHost:$activePort/api/files/upload")
                    .header("X-QuickDrop-Token", paired.authToken)
                    .header("X-File-Name", encodedName)
                    .header("X-File-Modified", modifiedMs.toString())
                    .header("Content-Encoding", "identity")
                    .header("Accept-Encoding", "identity")
                    .post(body)
                    .build()

                client.newCall(req).execute().use { resp ->
                    if (!resp.isSuccessful) error("Ошибка отправки $name (${resp.code})")
                }
                sentCount++
                val actualBytes = if (finalBytes > 0) finalBytes else size
                appendSpeedLog(context, "TX", name, actualBytes, finalSpeed, route)

                val sub = if (actualBytes > 0) {
                    "Отправлено на ПК • ${formatSizeMb(actualBytes)}"
                } else {
                    "Отправлено на ПК"
                }
                val speedRoute = "${formatSpeed(finalSpeed)} • $route"
                QuickDropState.pushHistory(
                    context,
                    HistoryItem(
                        kind = "file_up",
                        title = name,
                        subtitle = sub,
                        speedRoute = speedRoute
                    )
                )
            }
            } finally {
                if (hotspotStartedOnPc && turboClient != null && turboSession != null) {
                    runCatching {
                        val stopReq = Request.Builder()
                            .url("http://${turboSession!!.hostIp}:${turboSession!!.port}/api/hotspot/stop")
                            .header("X-QuickDrop-Token", paired.authToken)
                            .post("".toRequestBody(null))
                            .build()
                        turboClient.newCall(stopReq).execute().close()
                    }
                }
                turboSession?.release()
                if (hotspotStartedOnPc) {
                    runCatching {
                        val stopReq = Request.Builder()
                            .url("http://${pc.host}:${pc.port}/api/hotspot/stop")
                            .header("X-QuickDrop-Token", paired.authToken)
                            .post("".toRequestBody(null))
                            .build()
                        baseClient.newCall(stopReq).execute().close()
                    }
                }
            }
            sentCount
        }
    }

    /**
     * High-speed raw binary streaming download (1 MB BufferedInputStream/BufferedOutputStream + 4 MB TCP buffers)
     * into Samsung MediaStore (`Pictures/QuickDrop` for photos/videos, `Download/QuickDrop` for other files).
     */
    suspend fun downloadFileFromPc(
        context: Context,
        wifiBypass: WifiBypassNetwork,
        pc: DiscoveredPc,
        token: String,
        fileId: String,
        fileName: String,
        turboSession: TurboHotspotSession? = null
    ): Result<DownloadedFile> = withContext(Dispatchers.IO) {
        runCatching {
            val activeHost = turboSession?.hostIp ?: pc.host
            val activePort = turboSession?.port ?: pc.port
            val route = when {
                turboSession != null -> turboSession.routeLabel
                pc.viaTailscale -> "Tailscale"
                else -> "Wi-Fi"
            }
            val client = turboSession?.let { wifiBypass.createHttpClientForNetwork(it.network, longTransfer = true) }
                ?: wifiBypass.createHttpClient(
                    useWifiBypass = !pc.viaTailscale,
                    longTransfer = true,
                    connectTimeoutMs = if (pc.viaTailscale) 4000L else 1500L
                )
            val req = Request.Builder()
                .url("http://$activeHost:$activePort/api/files/download/$fileId")
                .header("X-QuickDrop-Token", token)
                .header("Accept-Encoding", "identity")
                .get()
                .build()

            val startTime = System.nanoTime()
            client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) error("HTTP ${resp.code}")
                val body = resp.body ?: error("Empty body")

                val lower = fileName.lowercase()
                val ext = lower.substringAfterLast('.', "")
                val detectedMime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
                    ?: "application/octet-stream"

                val (collection, relPath) = when {
                    lower.endsWith(".jpg") || lower.endsWith(".jpeg") || lower.endsWith(".png") ||
                        lower.endsWith(".webp") || lower.endsWith(".heic") || lower.endsWith(".heif") ||
                        lower.endsWith(".gif") || lower.endsWith(".dng") ->
                        MediaStore.Images.Media.EXTERNAL_CONTENT_URI to "${Environment.DIRECTORY_PICTURES}/QuickDrop"

                    lower.endsWith(".mp4") || lower.endsWith(".mov") || lower.endsWith(".mkv") ||
                        lower.endsWith(".webm") || lower.endsWith(".3gp") ->
                        MediaStore.Video.Media.EXTERNAL_CONTENT_URI to "${Environment.DIRECTORY_PICTURES}/QuickDrop"

                    else ->
                        MediaStore.Downloads.EXTERNAL_CONTENT_URI to "${Environment.DIRECTORY_DOWNLOADS}/QuickDrop"
                }

                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, fileName)
                    put(MediaStore.MediaColumns.MIME_TYPE, detectedMime)
                    put(MediaStore.MediaColumns.RELATIVE_PATH, relPath)
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }

                val resolver = context.contentResolver
                val destUri = resolver.insert(collection, values)
                    ?: error("Не удалось создать файл в хранилище ($relPath)")

                var totalBytes = 0L
                try {
                    val rawOut = resolver.openOutputStream(destUri)
                        ?: error("Не удалось открыть поток записи для $fileName")
                    BufferedOutputStream(rawOut, CHUNK_SIZE).use { out ->
                        BufferedInputStream(body.byteStream(), CHUNK_SIZE).use { input ->
                            val buf = ByteArray(CHUNK_SIZE)
                            while (true) {
                                val r = input.read(buf)
                                if (r == -1) break
                                out.write(buf, 0, r)
                                totalBytes += r
                            }
                        }
                        out.flush()
                    }

                    val doneValues = ContentValues().apply {
                        put(MediaStore.MediaColumns.IS_PENDING, 0)
                    }
                    resolver.update(destUri, doneValues, null, null)
                } catch (e: Exception) {
                    runCatching { resolver.delete(destUri, null, null) }
                    throw e
                }

                val elapsedSec = max(0.001, (System.nanoTime() - startTime) / 1_000_000_000.0)
                val speedMb = (totalBytes / (1024.0 * 1024.0)) / elapsedSec
                appendSpeedLog(context, "RX", fileName, totalBytes, speedMb, route)

                val sub = if (totalBytes > 0) {
                    "Отправлено на телефон • ${formatSizeMb(totalBytes)}"
                } else {
                    "Отправлено на телефон"
                }
                val speedRoute = "${formatSpeed(speedMb)} • $route"
                QuickDropState.pushHistory(
                    context,
                    HistoryItem(
                        kind = "file_down",
                        title = fileName,
                        subtitle = sub,
                        speedRoute = speedRoute
                    )
                )
                DownloadedFile(
                    fileName = fileName,
                    uri = destUri,
                    mimeType = detectedMime,
                    sizeBytes = totalBytes
                )
            }
        }
    }
}
