package com.quickdrop.app.network

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import com.quickdrop.app.data.PairedPc
import com.quickdrop.app.data.QuickDropPrefs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.SocketTimeoutException

data class DiscoveredPc(
    val deviceId: String,
    val name: String,
    val host: String,
    val port: Int = 53317,
    val viaTailscale: Boolean = false,
    val tsIp: String? = null,
    val tsDns: String? = null
)

object PcDiscovery {
    const val HTTP_PORT = 53317
    const val UDP_DISCOVERY_PORT = 53318

    /**
     * Zero-Config discovery cascade:
     * 1. UDP broadcast probe bound directly to physical TRANSPORT_WIFI (bypasses Happ / Xray / WireGuard VPN).
     * 2. Fallback to saved last LAN IP over Wi-Fi bypass.
     * 3. Fallback to saved Tailscale IP / MagicDNS over default network (mobile data / remote).
     */
    suspend fun discoverNearbyPcs(
        context: Context,
        wifiBypass: WifiBypassNetwork
    ): List<DiscoveredPc> = withContext(Dispatchers.IO) {
        val found = linkedMapOf<String, DiscoveredPc>()
        val prefs = QuickDropPrefs(context)
        val wifiNet = wifiBypass.wifiNetwork ?: wifiBypass.findCurrentPhysicalWifi()

        // Step 1: UDP broadcast bound to physical Wi-Fi socket (falls back cleanly on EPERM)
        runCatching {
            val socket = DatagramSocket()
            socket.broadcast = true
            socket.soTimeout = 700
            if (wifiNet != null) {
                try {
                    wifiNet.bindSocket(socket)
                } catch (_: Throwable) {
                    // EPERM under strict VPN / Lockdown -> continue with standard unbound UDP socket
                }
            }

            val probeJson = JSONObject().apply {
                put("type", "discover")
                put("device_id", prefs.deviceId)
            }.toString().toByteArray(Charsets.UTF_8)

            val bcastAddr = InetAddress.getByName("255.255.255.255")
            repeat(2) {
                socket.send(DatagramPacket(probeJson, probeJson.size, bcastAddr, UDP_DISCOVERY_PORT))
            }

            val buf = ByteArray(2048)
            val deadline = System.currentTimeMillis() + 1400
            while (System.currentTimeMillis() < deadline) {
                val pkt = DatagramPacket(buf, buf.size)
                try {
                    socket.receive(pkt)
                    val txt = String(pkt.data, 0, pkt.length, Charsets.UTF_8)
                    val json = JSONObject(txt)
                    if (json.optString("type") == "announce") {
                        val id = json.optString("device_id")
                        val name = json.optString("name", "Windows PC")
                        val port = json.optInt("port", HTTP_PORT)
                        val host = pkt.address.hostAddress ?: continue
                        val tsIp = json.optString("ts_ip").takeIf { it.isNotBlank() }
                        val tsDns = json.optString("ts_dns").takeIf { it.isNotBlank() }
                        found[id] = DiscoveredPc(
                            deviceId = id,
                            name = name,
                            host = host,
                            port = port,
                            viaTailscale = false,
                            tsIp = tsIp,
                            tsDns = tsDns
                        )
                    }
                } catch (_: SocketTimeoutException) {
                    break
                }
            }
            socket.close()
        }

        found.values.toList()
    }

    /**
     * Resolves the best reachable endpoint for an already-paired PC, strictly preferring direct LAN:
     * 1. Fast direct probe (450ms) to saved LAN IP over physical Wi-Fi bypass (no DERP / no VPN).
     * 2. Live UDP broadcast discovery over physical Wi-Fi bypass (in case LAN IP changed).
     * 3. Tailscale IP / MagicDNS fallback ONLY when local LAN is genuinely unreachable.
     */
    suspend fun resolvePairedPc(
        context: Context,
        wifiBypass: WifiBypassNetwork,
        paired: PairedPc
    ): DiscoveredPc? = withContext(Dispatchers.IO) {
        val hasWifi = (wifiBypass.wifiNetwork ?: wifiBypass.findCurrentPhysicalWifi()) != null

        // 1. Instant direct LAN IP probe (450ms timeout) over physical Wi-Fi bypass, then default routing fallback
        if (!paired.lastLanIp.isNullOrBlank()) {
            if (hasWifi) {
                val probed = probeHost(
                    wifiBypass = wifiBypass,
                    host = paired.lastLanIp,
                    useWifiBypass = true,
                    viaTailscale = false,
                    timeoutMs = 450L
                )
                if (probed != null && probed.deviceId == paired.pcId) {
                    QuickDropPrefs(context).updatePcNetwork(probed.host, probed.tsIp, probed.tsDns)
                    return@withContext probed
                }
            }
            // Fallback: try LAN IP via default routing table (when strict VPN blocks Wi-Fi bindSocket)
            val fallbackLan = probeHost(
                wifiBypass = wifiBypass,
                host = paired.lastLanIp,
                useWifiBypass = false,
                viaTailscale = false,
                timeoutMs = 600L
            )
            if (fallbackLan != null && fallbackLan.deviceId == paired.pcId) {
                QuickDropPrefs(context).updatePcNetwork(fallbackLan.host, fallbackLan.tsIp, fallbackLan.tsDns)
                return@withContext fallbackLan
            }
        }

        // 2. Live Wi-Fi UDP discovery (bypasses active VPN) in case PC's LAN IP changed
        if (hasWifi) {
            val nearby = discoverNearbyPcs(context, wifiBypass)
            val matched = nearby.firstOrNull { it.deviceId == paired.pcId }
            if (matched != null) {
                QuickDropPrefs(context).updatePcNetwork(matched.host, matched.tsIp, matched.tsDns)
                return@withContext matched
            }
        }

        // 3. Tailscale IP fallback (used ONLY when PC is not reachable on local Wi-Fi LAN)
        if (!paired.tsIp.isNullOrBlank()) {
            val probed = probeHost(
                wifiBypass = wifiBypass,
                host = paired.tsIp,
                useWifiBypass = false,
                viaTailscale = true,
                timeoutMs = 2500L
            )
            if (probed != null && probed.deviceId == paired.pcId) {
                return@withContext probed
            }
        }

        // 4. Tailscale MagicDNS fallback
        if (!paired.tsDns.isNullOrBlank()) {
            val probed = probeHost(
                wifiBypass = wifiBypass,
                host = paired.tsDns,
                useWifiBypass = false,
                viaTailscale = true,
                timeoutMs = 2500L
            )
            if (probed != null && probed.deviceId == paired.pcId) {
                return@withContext probed
            }
        }

        null
    }

    /** Fast 450ms check if the paired PC is reachable directly on local Wi-Fi LAN. */
    suspend fun tryDirectLanOnly(
        context: Context,
        wifiBypass: WifiBypassNetwork,
        paired: PairedPc
    ): DiscoveredPc? = withContext(Dispatchers.IO) {
        if ((wifiBypass.wifiNetwork ?: wifiBypass.findCurrentPhysicalWifi()) == null) return@withContext null
        if (!paired.lastLanIp.isNullOrBlank()) {
            val probed = probeHost(wifiBypass, paired.lastLanIp, useWifiBypass = true, viaTailscale = false, timeoutMs = 450L)
            if (probed != null && probed.deviceId == paired.pcId) {
                return@withContext probed
            }
        }
        val nearby = discoverNearbyPcs(context, wifiBypass)
        nearby.firstOrNull { it.deviceId == paired.pcId }?.also {
            QuickDropPrefs(context).updatePcNetwork(it.host, it.tsIp, it.tsDns)
        }
    }

    private fun probeHost(
        wifiBypass: WifiBypassNetwork,
        host: String,
        useWifiBypass: Boolean,
        viaTailscale: Boolean,
        timeoutMs: Long = 1500L
    ): DiscoveredPc? {
        return runCatching {
            val client = wifiBypass.createHttpClient(
                useWifiBypass = useWifiBypass,
                connectTimeoutMs = timeoutMs
            )
            val req = Request.Builder()
                .url("http://$host:$HTTP_PORT/api/info")
                .header("Accept-Encoding", "identity")
                .get()
                .build()
            client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) return@use null
                val json = JSONObject(resp.body?.string() ?: return@use null)
                DiscoveredPc(
                    deviceId = json.optString("device_id"),
                    name = json.optString("name", "Windows PC"),
                    host = host,
                    port = HTTP_PORT,
                    viaTailscale = viaTailscale,
                    tsIp = json.optString("ts_ip").takeIf { it.isNotBlank() },
                    tsDns = json.optString("ts_dns").takeIf { it.isNotBlank() }
                )
            }
        }.getOrNull()
    }

    suspend fun pairWithPc(
        context: Context,
        wifiBypass: WifiBypassNetwork,
        pc: DiscoveredPc,
        pin: String
    ): Result<PairedPc> = withContext(Dispatchers.IO) {
        runCatching {
            val prefs = QuickDropPrefs(context)
            val payload = JSONObject().apply {
                put("pin", pin.trim())
                put("device_id", prefs.deviceId)
                put("device_name", prefs.deviceName)
            }.toString()

            val req = Request.Builder()
                .url("http://${pc.host}:${pc.port}/api/pair")
                .post(payload.toRequestBody("application/json".toMediaType()))
                .build()

            val executePair = { useBypass: Boolean ->
                val client = wifiBypass.createHttpClient(useWifiBypass = useBypass)
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) error("Неверный PIN-код")
                    if (!resp.isSuccessful) error("Ошибка привязки (${resp.code})")
                    val json = JSONObject(resp.body?.string() ?: error("Пустой ответ"))
                    val paired = PairedPc(
                        pcId = json.optString("pc_id", pc.deviceId),
                        pcName = json.optString("pc_name", pc.name),
                        authToken = json.getString("token"),
                        lastLanIp = if (!pc.viaTailscale) pc.host else null,
                        tsIp = json.optString("ts_ip").takeIf { it.isNotBlank() } ?: pc.tsIp,
                        tsDns = json.optString("ts_dns").takeIf { it.isNotBlank() } ?: pc.tsDns
                    )
                    prefs.savePairedPc(paired)
                    paired
                }
            }

            if (!pc.viaTailscale) {
                runCatching { executePair(true) }.getOrElse { executePair(false) }
            } else {
                executePair(false)
            }
        }
    }

    /** Optional secondary mDNS listener using Android NsdManager for `_quickdrop._tcp.` */
    fun startNsdDiscovery(context: Context, onFound: (NsdServiceInfo) -> Unit): NsdManager.DiscoveryListener? {
        val nsd = context.getSystemService(Context.NSD_SERVICE) as? NsdManager ?: return null
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) {}
            override fun onServiceFound(service: NsdServiceInfo) {
                if (service.serviceType.contains("_quickdrop._tcp")) {
                    onFound(service)
                }
            }
            override fun onServiceLost(service: NsdServiceInfo) {}
            override fun onDiscoveryStopped(serviceType: String) {}
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {}
            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
        }
        runCatching {
            nsd.discoverServices("_quickdrop._tcp.", NsdManager.PROTOCOL_DNS_SD, listener)
        }
        return listener
    }
}
