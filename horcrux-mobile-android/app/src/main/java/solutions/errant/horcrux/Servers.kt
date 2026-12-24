package solutions.errant.horcrux

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/** A server the user signed in to before. Never holds a password. */
data class SavedServer(val address: String, val user: String, val remember: Boolean = false) {
    /** `192.168.1.20` for `https://192.168.1.20:8006`: what a person calls it. */
    val shortName: String get() = displayHost(address)
}

fun displayHost(address: String): String {
    val noScheme = address.substringAfter("://")
    val hostPort = noScheme.substringBefore('/')
    // IPv6 keeps its brackets, the standard ports are not worth showing
    return hostPort.removeSuffix(":443")
}

/** The list of saved servers (most recent first), in the app's private preferences. */
class ServerStore(ctx: Context) {
    private val p = ctx.getSharedPreferences("horcrux", Context.MODE_PRIVATE)

    fun all(): List<SavedServer> = try {
        val a = JSONArray(p.getString("servers", "[]"))
        (0 until a.length()).map { val o = a.getJSONObject(it); SavedServer(o.getString("address"), o.getString("user"), o.optBoolean("remember")) }
    } catch (_: Exception) { emptyList() }

    private fun write(l: List<SavedServer>) {
        val a = JSONArray()
        for (s in l) a.put(JSONObject().put("address", s.address).put("user", s.user).put("remember", s.remember))
        p.edit().putString("servers", a.toString()).apply()
    }

    /** Add or move to the top (same address and user = same entry). */
    fun save(s: SavedServer) = write(listOf(s) + all().filterNot { it.address == s.address && it.user == s.user }.take(19))

    fun forget(s: SavedServer) = write(all().filterNot { it.address == s.address && it.user == s.user })

    fun find(address: String, user: String) = all().firstOrNull { it.address == address && it.user == user }
}

/** The per-VM choice of how to show it (`desktop`, `gaming`, `console`); none = automatic. */
fun Prefs.vmProfile(node: String, vm: String): String? = choice("vmprofile:$node:$vm")
fun Prefs.setVmProfile(node: String, vm: String, profile: String?) = setChoice("vmprofile:$node:$vm", profile)
