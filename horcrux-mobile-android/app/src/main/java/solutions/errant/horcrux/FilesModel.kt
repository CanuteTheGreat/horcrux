package solutions.errant.horcrux

import org.json.JSONObject
import java.util.Locale

/** One entry of a guest folder listing. */
data class FileEntry(val name: String, val dir: Boolean, val size: Long, val mtime: Long)

/**
 * What the client core reports on the files channel (`on_files` JSON, see
 * crates/horcrux-console-client/src/files.rs): listings, transfer progress,
 * results and the guest printer's jobs.
 */
sealed class FilesEvent {
    data class Listing(val req: Int, val path: String, val root: String, val entries: List<FileEntry>, val error: String?) : FilesEvent()
    data class Progress(val id: Int, val up: Boolean, val name: String, val bytes: Long, val size: Long) : FilesEvent()
    data class Done(val id: Int, val up: Boolean, val name: String, val size: Long, val path: String) : FilesEvent()
    data class Failed(val id: Int, val name: String, val error: String) : FilesEvent()
    data class Print(val id: Long, val name: String, val size: Long, val mime: String, val path: String) : FilesEvent()

    companion object {
        /** The event in [json], or null for anything this app does not know (it must never crash the session). */
        fun parse(json: String): FilesEvent? {
            val m = try { JSONObject(json) } catch (_: Exception) { return null }
            return when (m.optString("t")) {
                "listing" -> {
                    val arr = m.optJSONArray("entries")
                    val list = ArrayList<FileEntry>()
                    if (arr != null) for (i in 0 until arr.length()) {
                        val e = arr.optJSONObject(i) ?: continue
                        val name = e.optString("name")
                        if (name.isEmpty()) continue
                        list.add(FileEntry(name, e.optBoolean("dir"), e.optLong("size"), e.optLong("mtime")))
                    }
                    val err = if (m.isNull("error")) null else m.optString("error").ifEmpty { null }
                    Listing(m.optInt("req"), m.optString("path"), m.optString("root"), list, err)
                }
                "progress" -> Progress(m.optInt("id"), m.optBoolean("up"), m.optString("name"), m.optLong("bytes"), m.optLong("size"))
                "done" -> Done(m.optInt("id"), m.optBoolean("up"), m.optString("name"), m.optLong("size"), m.optString("path"))
                "failed" -> Failed(m.optInt("id"), m.optString("name"), m.optString("error"))
                "print" -> Print(m.optLong("id"), m.optString("name"), m.optLong("size"), m.optString("mime").ifEmpty { "application/pdf" }, m.optString("path"))
                else -> null
            }
        }
    }
}

enum class XferState { RUNNING, DONE, FAILED, CANCELLED }

/** An upload or download of this session. [path]: download = the local file, upload = where it is in the guest. */
class Transfer(val id: Int, val up: Boolean, val name: String, var size: Long) {
    var bytes = 0L
    var state = XferState.RUNNING
    var error = ""
    var path = ""
    val finished get() = state != XferState.RUNNING
    val fraction get() = if (size > 0) (bytes.toFloat() / size).coerceIn(0f, 1f) else if (state == XferState.DONE) 1f else 0f
}

/** A job the guest printed, now a local PDF. */
data class PrintJob(val id: Long, val name: String, val size: Long, val mime: String, val path: String)

data class Crumb(val label: String, val path: String)

/**
 * Everything the files sheet shows: the current guest folder, the transfers
 * and the print jobs. Pure state (no Android types), driven by [apply] with
 * the core's events and by the user's actions, so it is unit-tested.
 */
class FilesState(showHidden: Boolean = true) {
    var showHidden = showHidden
        set(v) { field = v; entries = sorted(all, v) }
    private var all: List<FileEntry> = emptyList()
    var path = ""
        private set
    var root = ""
        private set
    var entries: List<FileEntry> = emptyList()
        private set
    /** the folder shown comes from a request still in flight */
    var loading = false
        private set
    /** why the last listing failed (shown instead of the entries) */
    var error: String? = null
        private set
    val transfers = LinkedHashMap<Int, Transfer>()
    val prints = ArrayList<PrintJob>()

    private var nextReq = 1
    private var latestReq = 0
    private var nextId = 1

    /** A listing request number for the folder to show next; answers to older requests are dropped. */
    fun beginList(): Int {
        latestReq = nextReq++
        loading = true
        return latestReq
    }

    fun newTransferId(): Int = nextId++

    fun startTransfer(id: Int, up: Boolean, name: String, size: Long): Transfer =
        Transfer(id, up, name, size).also { transfers[id] = it }

    /** The user cancelled: later events for the transfer are ignored. */
    fun cancel(id: Int): Boolean {
        val t = transfers[id] ?: return false
        if (t.finished) return false
        t.state = XferState.CANCELLED
        return true
    }

    /** A failure the app found itself (no space, too big, unreadable file). */
    fun failLocal(id: Int, up: Boolean, name: String, why: String): Transfer {
        val t = transfers.getOrPut(id) { Transfer(id, up, name, 0) }
        t.state = XferState.FAILED
        t.error = why
        return t
    }

    /** Remove finished transfers; the ids removed (their cache files can go). */
    fun clearFinished(): List<Transfer> {
        val gone = transfers.values.filter { it.finished }
        for (t in gone) transfers.remove(t.id)
        return gone
    }

    fun removePrint(id: Long): PrintJob? {
        val i = prints.indexOfFirst { it.id == id }
        return if (i >= 0) prints.removeAt(i) else null
    }

    /** What changed, so the UI refreshes only what it must. */
    enum class Change { NONE, LISTING, TRANSFERS, PRINT }

    fun apply(e: FilesEvent): Change = when (e) {
        is FilesEvent.Listing -> {
            if (e.req != latestReq) Change.NONE
            else {
                loading = false
                if (e.error != null) {
                    error = e.error
                } else {
                    error = null
                    path = e.path.trim('/')
                    root = e.root
                    all = e.entries
                    entries = sorted(all, showHidden)
                }
                Change.LISTING
            }
        }
        is FilesEvent.Progress -> {
            val t = transfers.getOrPut(e.id) { Transfer(e.id, e.up, e.name, e.size) }
            if (t.finished) Change.NONE else { t.bytes = e.bytes; if (e.size > 0) t.size = e.size; Change.TRANSFERS }
        }
        is FilesEvent.Done -> {
            val t = transfers.getOrPut(e.id) { Transfer(e.id, e.up, e.name, e.size) }
            if (t.finished) Change.NONE else { t.state = XferState.DONE; t.bytes = e.size; t.size = e.size; t.path = e.path; Change.TRANSFERS }
        }
        is FilesEvent.Failed -> {
            val t = transfers.getOrPut(e.id) { Transfer(e.id, true, e.name, 0) }
            if (t.finished) Change.NONE else { t.state = XferState.FAILED; t.error = e.error.ifEmpty { "failed" }; Change.TRANSFERS }
        }
        is FilesEvent.Print -> {
            prints.removeAll { it.id == e.id }
            prints.add(PrintJob(e.id, e.name, e.size, e.mime, e.path))
            Change.PRINT
        }
    }

    fun breadcrumb(): List<Crumb> {
        val out = arrayListOf(Crumb(root.ifEmpty { "/" }, ""))
        var acc = ""
        for (p in path.split('/').filter { it.isNotEmpty() }) {
            acc = join(acc, p)
            out.add(Crumb(p, acc))
        }
        return out
    }

    fun childPath(name: String) = join(path, name)
    fun parentPath(): String? = if (path.isEmpty()) null else path.substringBeforeLast('/', "")

    companion object {
        fun join(dir: String, name: String) = if (dir.isEmpty()) name else "$dir/$name"

        /** Folders first, then files, each by name without regard to case. */
        fun sorted(list: List<FileEntry>, showHidden: Boolean = true): List<FileEntry> =
            list.filter { showHidden || !it.name.startsWith(".") }
                .sortedWith(compareBy<FileEntry>({ !it.dir }, { it.name.lowercase(Locale.ROOT) }, { it.name }))

        fun formatSize(n: Long): String = when {
            n < 1024 -> "$n B"
            n < 1L shl 20 -> String.format(Locale.US, "%.1f KB", n / 1024.0)
            n < 1L shl 30 -> String.format(Locale.US, "%.1f MB", n / 1048576.0)
            else -> String.format(Locale.US, "%.2f GB", n / 1073741824.0)
        }

        /** A name safe to use as a local file name (the document picker may give anything). */
        fun safeName(name: String): String {
            val n = name.substringAfterLast('/').substringAfterLast('\\').filter { it >= ' ' && it != '\u007f' }.trim().trimStart('.')
            return n.ifEmpty { "file" }.take(200)
        }
    }
}
