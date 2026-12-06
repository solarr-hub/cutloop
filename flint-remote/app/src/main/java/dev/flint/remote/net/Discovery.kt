package dev.flint.remote.net

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import dev.flint.remote.data.DiscoveredTv
import dev.flint.remote.net.lightning.Http
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import okhttp3.Request
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException

/**
 * Finds Fire TVs on the local network two ways, in parallel:
 *
 *  1. SSDP/DIAL search (what casting apps use). Gives the TV's real name and model.
 *  2. A quick sweep of the local /24 for the DIAL port, confirmed by asking for the
 *     Fire TV remote app. Catches TVs on routers that drop multicast.
 */
class Discovery(private val context: Context) {

    data class LocalNetwork(val address: Inet4Address, val prefixLength: Int)

    fun localNetwork(): LocalNetwork? {
        val cm = context.getSystemService(ConnectivityManager::class.java) ?: return null
        val candidates = buildList {
            cm.activeNetwork?.let { add(it) }
            @Suppress("DEPRECATION")
            cm.allNetworks.forEach { if (it != cm.activeNetwork) add(it) }
        }
        for (network in candidates) {
            val caps = cm.getNetworkCapabilities(network) ?: continue
            val local = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            if (!local) continue
            val link = cm.getLinkProperties(network) ?: continue
            val v4 = link.linkAddresses.firstOrNull { it.address is Inet4Address && !it.address.isLoopbackAddress }
                ?: continue
            return LocalNetwork(v4.address as Inet4Address, v4.prefixLength)
        }
        return null
    }

    /** Emits each TV as it's found. Completes after roughly [durationMs]. */
    fun scan(durationMs: Long = 6_000): Flow<DiscoveredTv> = channelFlow {
        val wifi = context.applicationContext.getSystemService(WifiManager::class.java)
        val lock = wifi?.createMulticastLock("flint-discovery")?.apply {
            setReferenceCounted(false)
            runCatching { acquire() }
        }
        val network = localNetwork()
        coroutineScope {
            launch { ssdp(durationMs) { send(it) } }
            if (network != null) launch { sweep(network) { send(it) } }
        }
        runCatching { lock?.release() }
        close()
        awaitClose { runCatching { lock?.release() } }
    }.flowOn(Dispatchers.IO)

    // ---------------------------------------------------------------- SSDP / DIAL

    private suspend fun ssdp(durationMs: Long, emit: suspend (DiscoveredTv) -> Unit) {
        val seen = HashSet<String>()
        val socket = runCatching {
            DatagramSocket(null).apply {
                reuseAddress = true
                soTimeout = 500
                bind(InetSocketAddress(0))
            }
        }.getOrNull() ?: return
        try {
            val group = InetAddress.getByName("239.255.255.250")
            val searches = listOf(
                "urn:dial-multiscreen-org:service:dial:1",
                "urn:schemas-upnp-org:device:MediaRenderer:1",
            )
            val deadline = System.currentTimeMillis() + durationMs
            var nextSend = 0L
            val buf = ByteArray(4096)
            while (System.currentTimeMillis() < deadline) {
                val now = System.currentTimeMillis()
                if (now >= nextSend) {
                    for (st in searches) {
                        val msg = "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\n" +
                            "MAN: \"ssdp:discover\"\r\nMX: 2\r\nST: $st\r\n\r\n"
                        val bytes = msg.toByteArray()
                        runCatching { socket.send(DatagramPacket(bytes, bytes.size, group, 1900)) }
                    }
                    nextSend = now + 2_000
                }
                val packet = DatagramPacket(buf, buf.size)
                try {
                    socket.receive(packet)
                } catch (e: SocketTimeoutException) {
                    continue
                } catch (e: IOException) {
                    break
                }
                val host = packet.address?.hostAddress ?: continue
                if (!seen.add(host)) continue
                val headers = parseHeaders(String(packet.data, 0, packet.length))
                val location = headers["location"] ?: continue
                describe(host, location, headers["usn"])?.let { emit(it) }
            }
        } finally {
            socket.close()
        }
    }

    /** Reads the UPnP device description and keeps it only if it's an Amazon Fire TV. */
    private suspend fun describe(host: String, location: String, usn: String?): DiscoveredTv? =
        withContext(Dispatchers.IO) {
            val xml = runCatching {
                Http.plain.newCall(Request.Builder().url(location).build()).execute().use {
                    if (it.isSuccessful) it.body?.string() else null
                }
            }.getOrNull() ?: return@withContext null
            parseDescription(host, xml, usn)
        }

    // ---------------------------------------------------------------- subnet sweep

    private suspend fun sweep(network: LocalNetwork, emit: suspend (DiscoveredTv) -> Unit) = coroutineScope {
        val base = network.address.address
        val self = base[3].toInt() and 0xff
        // Only sweep the phone's own /24 even on larger subnets: fast and polite.
        val limit = Semaphore(48)
        for (last in 1..254) {
            if (last == self) continue
            val ip = "${base[0].toInt() and 0xff}.${base[1].toInt() and 0xff}.${base[2].toInt() and 0xff}.$last"
            launch {
                limit.withPermit {
                    if (portOpen(ip, LightningPortDial, 350) && isFireTvDial(ip)) {
                        emit(DiscoveredTv(host = ip, name = "Fire TV", source = "scan"))
                    }
                }
            }
        }
    }

    private fun portOpen(ip: String, port: Int, timeoutMs: Int): Boolean = try {
        Socket().use { it.connect(InetSocketAddress(ip, port), timeoutMs); true }
    } catch (e: IOException) {
        false
    }

    /** Fire TVs answer the DIAL app query for their own remote service. */
    private fun isFireTvDial(ip: String): Boolean = runCatching {
        Http.plain.newCall(Request.Builder().url("http://$ip:$LightningPortDial/apps/FireTVRemote").build())
            .execute().use { res ->
                val body = res.body?.string().orEmpty()
                res.code in 200..299 && body.contains("FireTVRemote", ignoreCase = true)
            }
    }.getOrDefault(false)

    companion object {
        private const val LightningPortDial = 8009

        fun parseHeaders(response: String): Map<String, String> =
            response.split("\r\n", "\n")
                .drop(1)
                .mapNotNull { line ->
                    val i = line.indexOf(':')
                    if (i <= 0) null else line.substring(0, i).trim().lowercase() to line.substring(i + 1).trim()
                }
                .toMap()

        fun parseDescription(host: String, xml: String, usn: String?): DiscoveredTv? {
            fun tag(name: String) = Regex("<$name>([^<]*)</$name>", RegexOption.IGNORE_CASE)
                .find(xml)?.groupValues?.get(1)?.trim()?.let(::unescapeXml)
            val manufacturer = tag("manufacturer").orEmpty()
            val model = tag("modelName")
            val isAmazon = manufacturer.contains("Amazon", ignoreCase = true) ||
                model?.startsWith("AFT", ignoreCase = true) == true
            if (!isAmazon) return null
            val uuid = (tag("UDN") ?: usn)?.substringAfter("uuid:")?.substringBefore("::")?.takeIf { it.isNotBlank() }
            val name = tag("friendlyName")?.takeIf { it.isNotBlank() } ?: "Fire TV"
            return DiscoveredTv(host = host, name = name, model = model, uuid = uuid, source = "ssdp")
        }

        private fun unescapeXml(s: String) = s
            .replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
            .replace("&apos;", "'").replace("&amp;", "&")
    }
}
