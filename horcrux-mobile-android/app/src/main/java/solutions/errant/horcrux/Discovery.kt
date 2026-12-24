package solutions.errant.horcrux

import android.content.Context
import android.net.ConnectivityManager
import java.net.Inet4Address
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import uniffi.horcrux_console_ffi.FoundNode
import uniffi.horcrux_console_ffi.probeNode

/**
 * Finds Horcrux servers on the home network: every address of the phone's own /24 is asked
 * (the core's `probeNode`: a read-only question the server answers without a login). No
 * location permission and no multicast: the same-network scan is all a home network needs.
 */
object Discovery {
    /** `192.168.1` for a phone at 192.168.1.57 on Wi-Fi/Ethernet, or null (no local network). */
    fun localPrefix(ctx: Context): Pair<String, Int>? {
        val cm = ctx.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        val net = cm.activeNetwork ?: return null
        val caps = cm.getNetworkCapabilities(net) ?: return null
        if (caps.hasTransport(android.net.NetworkCapabilities.TRANSPORT_CELLULAR) &&
            !caps.hasTransport(android.net.NetworkCapabilities.TRANSPORT_WIFI) &&
            !caps.hasTransport(android.net.NetworkCapabilities.TRANSPORT_ETHERNET)) return null
        val la = cm.getLinkProperties(net)?.linkAddresses?.firstOrNull { it.address is Inet4Address } ?: return null
        val b = la.address.address
        return "${b[0].toInt() and 255}.${b[1].toInt() and 255}.${b[2].toInt() and 255}" to (b[3].toInt() and 255)
    }

    /** Blocking: asks 1..254 of [prefix] with 32 at a time; [onFound] is called from worker threads. */
    fun scan(prefix: String, self: Int, cancelled: () -> Boolean, onFound: (FoundNode) -> Unit) {
        val pool = Executors.newFixedThreadPool(32)
        val seen = ConcurrentLinkedQueue<String>()
        for (i in 1..254) {
            if (i == self) continue
            pool.execute {
                if (cancelled()) return@execute
                val f = try { probeNode("$prefix.$i", 700) } catch (_: Exception) { null }
                if (f != null && seen.none { it == f.address }) { seen.add(f.address); onFound(f) }
            }
        }
        pool.shutdown()
        pool.awaitTermination(60, TimeUnit.SECONDS)
    }
}
