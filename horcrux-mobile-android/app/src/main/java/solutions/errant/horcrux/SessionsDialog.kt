package solutions.errant.horcrux

import android.app.Activity
import android.app.AlertDialog
import uniffi.horcrux_console_ffi.ConsoleException
import uniffi.horcrux_console_ffi.Node
import java.util.concurrent.Executor

internal fun Activity.showSessions(node: Node, vm: String, name: String, io: Executor, endId: String? = null) {
    io.execute {
        try {
            if (endId != null) node.endSession(vm, endId)
            val sessions = node.sessions(vm)
            runOnUiThread {
                if (isDestroyed || isFinishing) return@runOnUiThread
                val dialog = AlertDialog.Builder(this)
                    .setTitle(getString(R.string.sessions_title, name))
                    .setNegativeButton(R.string.close, null)
                    .setNeutralButton(R.string.refresh) { _, _ -> showSessions(node, vm, name, io) }
                if (sessions.isEmpty()) dialog.setMessage(R.string.sessions_empty)
                else dialog.setItems(sessions.map {
                    getString(R.string.session_row, it.user, it.profile,
                        getString(if (it.connected) R.string.session_connected else R.string.session_connecting),
                        it.started)
                }.toTypedArray()) { _, index ->
                    val selected = sessions[index]
                    AlertDialog.Builder(this)
                        .setTitle(getString(R.string.session_end_title, selected.user))
                        .setPositiveButton(R.string.session_end) { _, _ -> showSessions(node, vm, name, io, selected.id) }
                        .setNegativeButton(R.string.cancel) { _, _ -> showSessions(node, vm, name, io) }
                        .show()
                }
                dialog.show()
            }
        } catch (e: ConsoleException) {
            runOnUiThread {
                if (!isDestroyed && !isFinishing) {
                    AlertDialog.Builder(this).setTitle(R.string.sessions).setMessage(e.why)
                        .setPositiveButton(R.string.close, null).show()
                }
            }
        }
    }
}
