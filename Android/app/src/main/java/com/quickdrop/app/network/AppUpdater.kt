package com.quickdrop.app.network

import android.content.Context
import android.content.Intent
import androidx.core.content.FileProvider
import com.quickdrop.app.BuildConfig
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONObject
import java.io.File
import java.util.concurrent.TimeUnit

data class UpdateInfo(
    val remoteVersionName: String,
    val releaseNotes: String,
    val downloadUrl: String,
    val expectedSize: Long
)

sealed class UpdateCheckResult {
    data object UpToDate : UpdateCheckResult()
    data class Available(val info: UpdateInfo) : UpdateCheckResult()
    data class Error(val message: String) : UpdateCheckResult()
}

object AppUpdater {
    const val GITHUB_LATEST_RELEASE_URL =
        "https://api.github.com/repos/strud3ll/QuickDrop/releases/latest"

    private val client: OkHttpClient by lazy {
        OkHttpClient.Builder()
            .followRedirects(true)
            .followSslRedirects(true)
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(60, TimeUnit.SECONDS)
            .build()
    }

    private fun parseSemver(version: String): Triple<Int, Int, Int> {
        val clean = version.trim().removePrefix("v").removePrefix("V").substringBefore('-')
        val parts = clean.split('.')
        val major = parts.getOrNull(0)?.toIntOrNull() ?: 0
        val minor = parts.getOrNull(1)?.toIntOrNull() ?: 0
        val patch = parts.getOrNull(2)?.toIntOrNull() ?: 0
        return Triple(major, minor, patch)
    }

    private fun isRemoteNewer(remote: String, local: String): Boolean {
        val (rMaj, rMin, rPat) = parseSemver(remote)
        val (lMaj, lMin, lPat) = parseSemver(local)
        if (rMaj != lMaj) return rMaj > lMaj
        if (rMin != lMin) return rMin > lMin
        return rPat > lPat
    }

    suspend fun checkForUpdate(): UpdateCheckResult = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url(GITHUB_LATEST_RELEASE_URL)
                .header("User-Agent", "QuickDrop-Android")
                .header("Accept", "application/vnd.github+json")
                .get()
                .build()

            val json = client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) error("GitHub недоступен (${resp.code})")
                JSONObject(resp.body?.string() ?: error("Пустой ответ GitHub"))
            }

            val tagName = json.optString("tag_name").trim()
            if (tagName.isEmpty()) error("Некорректный тег релиза")
            val remoteVersion = tagName.removePrefix("v").removePrefix("V")

            if (!isRemoteNewer(remoteVersion, BuildConfig.VERSION_NAME)) {
                return@withContext UpdateCheckResult.UpToDate
            }

            val assets = json.optJSONArray("assets") ?: error("В релизе нет файлов")
            var apkUrl: String? = null
            var apkSize = -1L
            for (i in 0 until assets.length()) {
                val asset = assets.getJSONObject(i)
                if (asset.optString("name").equals("QuickDrop.apk", ignoreCase = true)) {
                    apkUrl = asset.optString("browser_download_url")
                    apkSize = asset.optLong("size", -1L)
                    break
                }
            }
            val finalUrl = apkUrl?.takeIf { it.isNotBlank() }
                ?: error("Файл QuickDrop.apk не найден в релизе")

            val notes = json.optString("body").trim()
                .ifBlank { "Улучшения стабильности и производительности QuickDrop." }

            UpdateCheckResult.Available(
                UpdateInfo(
                    remoteVersionName = remoteVersion,
                    releaseNotes = notes,
                    downloadUrl = finalUrl,
                    expectedSize = apkSize
                )
            )
        }.getOrElse { err ->
            UpdateCheckResult.Error(err.message ?: "Ошибка проверки обновлений")
        }
    }

    suspend fun downloadAndInstallApk(
        context: Context,
        info: UpdateInfo,
        onProgress: (Int) -> Unit
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val updatesDir = File(context.cacheDir, "updates").apply { mkdirs() }
            val apkFile = File(updatesDir, "QuickDrop_update.apk")

            val req = Request.Builder()
                .url(info.downloadUrl)
                .header("User-Agent", "QuickDrop-Android")
                .get()
                .build()

            client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) error("Ошибка загрузки APK (${resp.code})")
                val body = resp.body ?: error("Пустой ответ при загрузке APK")
                val total = if (body.contentLength() > 0) body.contentLength() else info.expectedSize
                var downloaded = 0L
                var lastPct = -1

                apkFile.outputStream().use { out ->
                    val buf = ByteArray(128 * 1024)
                    body.byteStream().use { input ->
                        while (true) {
                            val r = input.read(buf)
                            if (r == -1) break
                            out.write(buf, 0, r)
                            downloaded += r
                            if (total > 0) {
                                val pct = ((downloaded * 100) / total).toInt().coerceIn(0, 100)
                                if (pct != lastPct) {
                                    lastPct = pct
                                    onProgress(pct)
                                }
                            }
                        }
                    }
                    out.flush()
                }

                // Verify valid APK ZIP header ("PK")
                val header = apkFile.inputStream().use { ByteArray(2).apply { it.read(this) } }
                if (header[0] != 'P'.code.toByte() || header[1] != 'K'.code.toByte()) {
                    apkFile.delete()
                    error("Скачанный файл не является APK")
                }
            }

            onProgress(100)
            val uri = FileProvider.getUriForFile(context, "com.quickdrop.app.fileprovider", apkFile)
            val installIntent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(installIntent)
        }
    }
}
