package solutions.errant.horcrux

import android.content.Context
import uniffi.horcrux_console_ffi.ConsoleException
import uniffi.horcrux_console_ffi.Node
import uniffi.horcrux_console_ffi.NodeConfig

/**
 * What the app remembers: the last node and user, certificates the user
 * chose to trust (per node), and the user's own console choices (touch
 * mode, virtual gamepad, data saver), like the web client's localStorage.
 * Passwords are never stored.
 */
class Prefs(ctx: Context) {
    private val p = ctx.getSharedPreferences("horcrux", Context.MODE_PRIVATE)

    var node: String
        get() = p.getString("node", "") ?: ""
        set(v) = p.edit().putString("node", v).apply()
    var user: String
        get() = p.getString("user", "") ?: ""
        set(v) = p.edit().putString("user", v).apply()
    var profile: String
        get() = p.getString("profile", "") ?: ""
        set(v) = p.edit().putString("profile", v).apply()

    fun trusted(node: String): String = p.getString("trust:$node", "") ?: ""
    fun trust(node: String, fp: String) = p.edit().putString("trust:$node", fp).apply()

    /** "on" / "off" / null (follow the node's setting). */
    fun choice(key: String): String? = p.getString("choice:$key", null)
    fun setChoice(key: String, v: String?) = p.edit().apply { if (v == null) remove("choice:$key") else putString("choice:$key", v) }.apply()

    /** ICE/DTLS connect timeout of a session (ms); a setting with a default. */
    var connectTimeoutMs: Long
        get() = p.getLong("connect_timeout_ms", 15_000)
        set(v) = p.edit().putLong("connect_timeout_ms", v).apply()
    /** Show hidden entries (names starting with a dot) in the files sheet. */
    var filesShowHidden: Boolean
        get() = p.getBoolean("files_show_hidden", true)
        set(v) = p.edit().putBoolean("files_show_hidden", v).apply()
    /** Largest upload the app accepts (bytes); 0 = only the node's own limit applies. */
    var filesMaxUploadBytes: Long
        get() = p.getLong("files_max_upload_bytes", 0)
        set(v) = p.edit().putLong("files_max_upload_bytes", v).apply()
    /** Free space (bytes) that must stay on the device after an upload is copied to the cache. */
    var filesMinFreeBytes: Long
        get() = p.getLong("files_min_free_bytes", 64L shl 20)
        set(v) = p.edit().putLong("files_min_free_bytes", v).apply()
    /** Widest the files sheet gets on a tablet (dp). */
    var filesSheetMaxDp: Int
        get() = p.getInt("files_sheet_max_dp", 640)
        set(v) = p.edit().putInt("files_sheet_max_dp", v).apply()
    /** Play the guest's audio. */
    var audio: Boolean
        get() = p.getBoolean("audio", true)
        set(v) = p.edit().putBoolean("audio", v).apply()
}

/** The logged-in node, shared by the screens of one app process. */
object Connection {
    @Volatile var node: Node? = null
    @Volatile var config: NodeConfig? = null
}

/**
 * Network trouble that a second try can cure (the connection could not be set up,
 * was reset or timed out), as against an answer of the node (wrong password, not
 * allowed, VM gone), which retrying would only repeat.
 */
fun ConsoleException.isTransient(): Boolean = this is ConsoleException.Failed &&
    Regex("error sending request|timed out|timeout|connection (reset|refused|closed|error)|connect error|unreachable|broken pipe|dns", RegexOption.IGNORE_CASE)
        .containsMatchIn(reason)

/**
 * Run a network call; a transient failure is tried again with a growing pause
 * (1 s, 2 s, 4 s ...), `onRetry(attempt, reason)` says so. After the last attempt the
 * failure goes to the caller, who shows it with a Retry button.
 */
fun <T> retrying(attempts: Int = 4, onRetry: (Int, String) -> Unit = { _, _ -> }, call: () -> T): T {
    var pause = 1000L
    var n = 1
    while (true) {
        try {
            return call()
        } catch (e: ConsoleException) {
            if (!e.isTransient() || n >= attempts) throw e
            onRetry(n, e.why)
            Thread.sleep(pause)
            pause *= 2
            n++
        }
    }
}

/** The message for the user, whichever way the core failed. */
val ConsoleException.why: String
    get() = when (this) {
        is ConsoleException.Untrusted -> reason
        is ConsoleException.Failed -> reason
    }
