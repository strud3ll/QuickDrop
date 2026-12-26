package com.quickdrop.app.network

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiNetworkSpecifier
import android.system.ErrnoException
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.Dns
import okhttp3.OkHttpClient
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.TimeUnit
import javax.net.SocketFactory
import kotlin.coroutines.resume

data class TurboHotspotSession(
    val network: Network,
    val hostIp: String,
    val port: Int,
    val band: String,
    private val onRelease: () -> Unit
) {
    val routeLabel: String
        get() = if (band.equals("5GHz", ignoreCase = true)) "Турбо 5 ГГц" else "Турбо (хот-спот)"

    fun release() = onRelease()
}

private const val TCP_BUFFER_SIZE = 4 * 1024 * 1024 // 4 MB SO_SNDBUF / SO_RCVBUF

/**
 * SocketFactory that configures TCP_NODELAY + 4 MB send/receive buffers and attempts to bind
 * sockets to the physical Wi-Fi Network (`wifiNetwork.bindSocket(socket)`).
 *
 * If an active VPN / Lockdown blocks `bindSocket` with `EPERM` (IOException / ErrnoException),
 * it silently falls back to a standard unbound Socket using the system routing table without
 * throwing an error to the user.
 */
private class HighSpeedSocketFactory(
    private val wifiNetwork: Network?
) : SocketFactory() {

    private fun createAndTuneUnbound(): Socket {
        val socket = Socket()
        if (wifiNetwork != null) {
            try {
                wifiNetwork.bindSocket(socket)
            } catch (_: IOException) {
                // EPERM (Operation not permitted) under strict VPN / Lockdown -> fallback to default routing
            } catch (_: ErrnoException) {
                // Fallback to default routing
            } catch (_: SecurityException) {
                // Fallback to default routing
            } catch (_: Throwable) {
                // Fallback to default routing
            }
        }
        runCatching {
            socket.tcpNoDelay = true
            socket.sendBufferSize = TCP_BUFFER_SIZE
            socket.receiveBufferSize = TCP_BUFFER_SIZE
        }
        return socket
    }

    override fun createSocket(): Socket = createAndTuneUnbound()

    override fun createSocket(host: String, port: Int): Socket {
        val s = createAndTuneUnbound()
        s.connect(InetSocketAddress(host, port))
        return s
    }

    override fun createSocket(host: String, port: Int, localHost: InetAddress, localPort: Int): Socket {
        val s = createAndTuneUnbound()
        s.bind(InetSocketAddress(localHost, localPort))
        s.connect(InetSocketAddress(host, port))
        return s
    }

    override fun createSocket(host: InetAddress, port: Int): Socket {
        val s = createAndTuneUnbound()
        s.connect(InetSocketAddress(host, port))
        return s
    }

    override fun createSocket(address: InetAddress, port: Int, localAddress: InetAddress, localPort: Int): Socket {
        val s = createAndTuneUnbound()
        s.bind(InetSocketAddress(localAddress, localPort))
        s.connect(InetSocketAddress(address, port))
        return s
    }
}

/**
 * Holds a direct reference to the physical Wi-Fi Network (`TRANSPORT_WIFI`, `NOT_VPN`)
 * so local discovery and LAN transfers bypass active VPNs (Happ / Xray / WireGuard)
 * when allowed by Android, and gracefully fall back to standard routing on EPERM.
 */
class WifiBypassNetwork(context: Context) {
    private val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager

    @Volatile
    var wifiNetwork: Network? = null
        private set

    private var callbackRegistered = false

    private val wifiCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            wifiNetwork = network
        }

        override fun onLost(network: Network) {
            if (wifiNetwork == network) {
                wifiNetwork = findCurrentPhysicalWifi()
            }
        }
    }

    fun startMonitoring() {
        wifiNetwork = findCurrentPhysicalWifi()
        if (callbackRegistered) return
        val req = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        runCatching {
            cm.registerNetworkCallback(req, wifiCallback)
            callbackRegistered = true
        }
    }

    fun stopMonitoring() {
        if (!callbackRegistered) return
        runCatching { cm.unregisterNetworkCallback(wifiCallback) }
        callbackRegistered = false
    }

    @Suppress("DEPRECATION")
    fun findCurrentPhysicalWifi(): Network? {
        return cm.allNetworks.firstOrNull { net ->
            val caps = cm.getNetworkCapabilities(net) ?: return@firstOrNull false
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) &&
                caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
        }
    }

    fun isThirdPartyVpnActive(): Boolean {
        val active = cm.activeNetwork ?: return false
        val caps = cm.getNetworkCapabilities(active) ?: return false
        return caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
    }

    /**
     * Creates a high-speed OkHttpClient with 4 MB TCP buffers & TCP_NODELAY.
     * When `useWifiBypass` is true, attempts to bind sockets to physical Wi-Fi,
     * falling back seamlessly to default routing if `bindSocket` fails with EPERM.
     */
    fun createHttpClient(
        useWifiBypass: Boolean,
        longTransfer: Boolean = false,
        connectTimeoutMs: Long = 3000L
    ): OkHttpClient {
        val net = if (useWifiBypass) (wifiNetwork ?: findCurrentPhysicalWifi()) else null
        val builder = OkHttpClient.Builder()
            .connectTimeout(connectTimeoutMs, TimeUnit.MILLISECONDS)
            .readTimeout(if (longTransfer) 0 else 15, TimeUnit.SECONDS)
            .writeTimeout(if (longTransfer) 0 else 15, TimeUnit.SECONDS)
            .pingInterval(25, TimeUnit.SECONDS)
            .socketFactory(HighSpeedSocketFactory(net))

        if (net != null) {
            builder.dns(object : Dns {
                override fun lookup(hostname: String): List<InetAddress> {
                    return runCatching { net.getAllByName(hostname).toList() }
                        .getOrElse { Dns.SYSTEM.lookup(hostname) }
                }
            })
        }
        return builder.build()
    }

    fun createHttpClientForNetwork(network: Network, longTransfer: Boolean = true): OkHttpClient {
        return OkHttpClient.Builder()
            .connectTimeout(5000L, TimeUnit.MILLISECONDS)
            .readTimeout(if (longTransfer) 0 else 15, TimeUnit.SECONDS)
            .writeTimeout(if (longTransfer) 0 else 15, TimeUnit.SECONDS)
            .socketFactory(HighSpeedSocketFactory(network))
            .build()
    }

    /**
     * Connects directly to the PC's Mobile Hotspot via `WifiNetworkSpecifier` without
     * using mobile data (`.removeCapability(NET_CAPABILITY_INTERNET)` is mandatory).
     * Waits up to 20 seconds for user confirmation & DHCP.
     */
    suspend fun connectToTurboHotspot(
        ssid: String,
        password: String,
        hostIp: String,
        port: Int,
        band: String = "5GHz",
        timeoutMs: Long = 20_000L
    ): TurboHotspotSession? {
        return withTimeoutOrNull(timeoutMs) {
            suspendCancellableCoroutine { cont ->
                val specifier = WifiNetworkSpecifier.Builder()
                    .setSsid(ssid)
                    .setWpa2Passphrase(password)
                    .build()

                val request = NetworkRequest.Builder()
                    .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                    .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .setNetworkSpecifier(specifier)
                    .build()

                val callback = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                        if (cont.isActive) {
                            cont.resume(
                                TurboHotspotSession(
                                    network = network,
                                    hostIp = hostIp,
                                    port = port,
                                    band = band,
                                    onRelease = { runCatching { cm.unregisterNetworkCallback(this) } }
                                )
                            )
                        }
                    }

                    override fun onUnavailable() {
                        runCatching { cm.unregisterNetworkCallback(this) }
                        if (cont.isActive) cont.resume(null)
                    }
                }

                cont.invokeOnCancellation {
                    runCatching { cm.unregisterNetworkCallback(callback) }
                }

                try {
                    cm.requestNetwork(request, callback)
                } catch (_: Throwable) {
                    if (cont.isActive) cont.resume(null)
                }
            }
        }
    }
}
