package com.quickdrop.app.data

import android.content.Context
import android.os.Build
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID

data class PairedPc(
    val pcId: String,
    val pcName: String,
    val authToken: String,
    val lastLanIp: String?,
    val tsIp: String?,
    val tsDns: String?
)

data class HistoryItem(
    val id: String = UUID.randomUUID().toString(),
    val kind: String, // "file_up", "file_down"
    val title: String,
    val subtitle: String,
    val speedRoute: String? = null,
    val timestampMs: Long = System.currentTimeMillis()
)

enum class LinkMode {
    SEARCHING,
    WIFI,
    TAILSCALE,
    PAUSED
}

object QuickDropState {
    private val _linkMode = MutableStateFlow(LinkMode.SEARCHING)
    val linkMode: StateFlow<LinkMode> = _linkMode.asStateFlow()

    private val _activePcHost = MutableStateFlow<String?>(null)
    val activePcHost: StateFlow<String?> = _activePcHost.asStateFlow()

    private val _history = MutableStateFlow<List<HistoryItem>>(emptyList())
    val history: StateFlow<List<HistoryItem>> = _history.asStateFlow()

    @Volatile
    var lastRemoteClipHash: String? = null

    @Volatile
    var lastSentClipHash: String? = null

    fun setLinkMode(mode: LinkMode, host: String? = null) {
        _linkMode.value = mode
        if (host != null || mode == LinkMode.SEARCHING || mode == LinkMode.PAUSED) {
            _activePcHost.value = host
        }
    }

    fun loadHistory(context: Context) {
        val prefs = QuickDropPrefs(context)
        _history.value = prefs.getHistory()
    }

    fun pushHistory(context: Context, item: HistoryItem) {
        val updated = (listOf(item) + _history.value).take(30)
        _history.value = updated
        QuickDropPrefs(context).saveHistory(updated)
    }

    fun clearHistory(context: Context) {
        _history.value = emptyList()
        QuickDropPrefs(context).saveHistory(emptyList())
    }
}

class QuickDropPrefs(context: Context) {
    private val prefs = context.getSharedPreferences("quickdrop_prefs", Context.MODE_PRIVATE)

    val deviceId: String
        get() {
            var id = prefs.getString("device_id", null)
            if (id == null) {
                id = UUID.randomUUID().toString()
                prefs.edit().putString("device_id", id).apply()
            }
            return id
        }

    val deviceName: String
        get() = "${Build.MANUFACTURER.replaceFirstChar { it.uppercase() }} ${Build.MODEL}"

    var isSyncPaused: Boolean
        get() = prefs.getBoolean("sync_paused", false)
        set(value) = prefs.edit().putBoolean("sync_paused", value).apply()

    var autoClipboard: Boolean
        get() = prefs.getBoolean("auto_clipboard", true)
        set(value) = prefs.edit().putBoolean("auto_clipboard", value).apply()

    var autoHotspot: Boolean
        get() = prefs.getBoolean("auto_hotspot", true)
        set(value) = prefs.edit().putBoolean("auto_hotspot", value).apply()

    var vpnHintDismissed: Boolean
        get() = prefs.getBoolean("vpn_hint_dismissed", false)
        set(value) = prefs.edit().putBoolean("vpn_hint_dismissed", value).apply()

    fun getPairedPc(): PairedPc? {
        val token = prefs.getString("pc_token", null) ?: return null
        val pcId = prefs.getString("pc_id", null) ?: return null
        val pcName = prefs.getString("pc_name", "Windows PC") ?: "Windows PC"
        return PairedPc(
            pcId = pcId,
            pcName = pcName,
            authToken = token,
            lastLanIp = prefs.getString("pc_lan_ip", null),
            tsIp = prefs.getString("pc_ts_ip", null),
            tsDns = prefs.getString("pc_ts_dns", null)
        )
    }

    fun savePairedPc(pc: PairedPc) {
        prefs.edit()
            .putString("pc_id", pc.pcId)
            .putString("pc_name", pc.pcName)
            .putString("pc_token", pc.authToken)
            .putString("pc_lan_ip", pc.lastLanIp)
            .putString("pc_ts_ip", pc.tsIp)
            .putString("pc_ts_dns", pc.tsDns)
            .apply()
    }

    fun updatePcNetwork(lanIp: String?, tsIp: String?, tsDns: String?) {
        val editor = prefs.edit()
        if (!lanIp.isNullOrBlank()) editor.putString("pc_lan_ip", lanIp)
        if (!tsIp.isNullOrBlank()) editor.putString("pc_ts_ip", tsIp)
        if (!tsDns.isNullOrBlank()) editor.putString("pc_ts_dns", tsDns)
        editor.apply()
    }

    fun unpair() {
        prefs.edit()
            .remove("pc_id")
            .remove("pc_name")
            .remove("pc_token")
            .remove("pc_lan_ip")
            .remove("pc_ts_ip")
            .remove("pc_ts_dns")
            .apply()
    }

    fun getHistory(): List<HistoryItem> {
        val raw = prefs.getString("history_json", null) ?: return emptyList()
        val mbRegex = Regex("""(\d+[.,]\d+\s*МБ)""")
        val speedRouteRegex = Regex("""(\d+[.,]\d+\s*МБ/с)\s*\(([^)]+)\)""")
        return runCatching {
            val arr = JSONArray(raw)
            (0 until arr.length()).map { i ->
                val o = arr.getJSONObject(i)
                val kind = o.optString("kind")
                val rawSub = o.optString("subtitle")
                var savedSpeedRoute = o.optString("speed_route").takeIf { it.isNotBlank() }

                val srMatch = speedRouteRegex.find(rawSub)
                if (savedSpeedRoute == null && srMatch != null) {
                    val spd = srMatch.groupValues[1].replace('.', ',')
                    val rt = when (srMatch.groupValues[2].trim()) {
                        "LAN" -> "Wi-Fi"
                        else -> srMatch.groupValues[2].trim()
                    }
                    savedSpeedRoute = "$spd • $rt"
                }

                val mbMatch = mbRegex.find(rawSub)?.groupValues?.getOrNull(1)?.replace('.', ',')
                val cleanSub = when (kind) {
                    "file_up" -> if (mbMatch != null) "Отправлено на ПК • $mbMatch" else "Отправлено на ПК"
                    "file_down" -> if (mbMatch != null) "Отправлено на телефон • $mbMatch" else "Отправлено на телефон"
                    else -> rawSub
                }
                HistoryItem(
                    id = o.optString("id"),
                    kind = kind,
                    title = o.optString("title"),
                    subtitle = cleanSub,
                    speedRoute = savedSpeedRoute,
                    timestampMs = o.optLong("ts")
                )
            }.filter { it.kind == "file_up" || it.kind == "file_down" }
        }.getOrDefault(emptyList())
    }

    fun saveHistory(items: List<HistoryItem>) {
        val arr = JSONArray()
        items.forEach { item ->
            arr.put(
                JSONObject().apply {
                    put("id", item.id)
                    put("kind", item.kind)
                    put("title", item.title)
                    put("subtitle", item.subtitle)
                    if (!item.speedRoute.isNullOrBlank()) {
                        put("speed_route", item.speedRoute)
                    }
                    put("ts", item.timestampMs)
                }
            )
        }
        prefs.edit().putString("history_json", arr.toString()).apply()
    }
}
