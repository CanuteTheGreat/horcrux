package solutions.errant.horcrux

import android.app.Activity
import android.app.Dialog
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.text.TextUtils
import android.view.ContextThemeWrapper
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.Window
import android.view.WindowManager
import android.widget.BaseAdapter
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import com.google.android.material.button.MaterialButton
import kotlin.math.min
import kotlin.math.roundToInt

/** What the files sheet asks of the console screen. */
interface FilesHost {
    fun listDir(path: String)
    fun download(path: String, name: String)
    fun pickUpload()
    fun cancelTransfer(id: Int)
    fun clearFinished()
    fun save(t: Transfer)
    fun share(t: Transfer)
}

/**
 * The files sheet of the console: the guest's current folder (breadcrumb, up,
 * folders first), a tap opens a folder or downloads a file, Upload picks files
 * from the device, and the transfers list shows progress, errors and (for a
 * finished download) Save and Share. Light and dark follow the device; the
 * sheet is a bottom sheet on a phone and a centred panel on a tablet. All
 * views are built here from [FilesState] ([render] and [renderTransfers]
 * refresh them), so a theme or rotation change just builds the sheet again.
 */
class FilesSheet(
    private val activity: Activity,
    private val state: FilesState,
    private val host: FilesHost,
    private val title: String,
    private val maxWidthDp: Int,
) {
    private val ctx = ContextThemeWrapper(activity, R.style.Theme_Horcrux)
    private val dm = activity.resources.displayMetrics
    private fun dp(v: Int) = (v * dm.density).roundToInt()
    private fun color(id: Int) = activity.getColor(id)

    private val dialog = Dialog(ctx)
    private lateinit var crumbs: LinearLayout
    private lateinit var crumbScroll: HorizontalScrollView
    private lateinit var btnUp: MaterialButton
    private lateinit var note: TextView
    private lateinit var list: ListView
    private lateinit var xferHead: LinearLayout
    private lateinit var xferScroll: ScrollView
    private lateinit var xferBox: LinearLayout
    private lateinit var btnClear: MaterialButton
    private val rows = HashMap<Int, XferRow>()

    val showing get() = dialog.isShowing

    private class XferRow(
        val box: LinearLayout, val label: TextView, val status: TextView, val bar: ProgressBar,
        val cancel: MaterialButton, val save: MaterialButton, val share: MaterialButton,
    )

    private fun textButton(label: String, id: Int = View.NO_ID, filled: Boolean = false, onClick: () -> Unit) =
        MaterialButton(ctx, null, if (filled) com.google.android.material.R.attr.materialButtonStyle else androidx.appcompat.R.attr.borderlessButtonStyle).apply {
            text = label; isAllCaps = false; minHeight = dp(48); minimumHeight = dp(48); minWidth = dp(64); minimumWidth = dp(64)
            insetTop = 0; insetBottom = 0
            if (id != View.NO_ID) this.id = id
            setOnClickListener { onClick() }
        }

    private fun text(size: Float, colorId: Int, bold: Boolean = false) = TextView(ctx).apply {
        textSize = size; setTextColor(color(colorId))
        if (bold) setTypeface(typeface, Typeface.BOLD)
    }

    fun show() {
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE)
        dialog.setContentView(build())
        val w = dialog.window!!
        w.setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
        val width = min(dm.widthPixels, dp(maxWidthDp))
        w.setLayout(width, (dm.heightPixels * 0.88).roundToInt())
        w.setGravity(Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL)
        w.addFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND)
        w.setDimAmount(0.5f)
        dialog.show()
        // the console is full screen: the sheet keeps it that way
        WindowCompat.getInsetsController(w, w.decorView).hide(WindowInsetsCompat.Type.systemBars())
        render()
    }

    fun dismiss() { if (dialog.isShowing) dialog.dismiss() }

    fun onDismiss(f: () -> Unit) = dialog.setOnDismissListener { f() }

    private fun build(): View {
        val root = LinearLayout(ctx).apply {
            id = R.id.files_sheet
            orientation = LinearLayout.VERTICAL
            setPadding(dp(8), dp(8), dp(8), dp(8))
            background = GradientDrawable().apply {
                setColor(color(R.color.surface))
                cornerRadii = floatArrayOf(dp(16).toFloat(), dp(16).toFloat(), dp(16).toFloat(), dp(16).toFloat(), 0f, 0f, 0f, 0f)
            }
        }
        val head = LinearLayout(ctx).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
        head.addView(text(18f, R.color.on_surface, true).apply {
            text = title; maxLines = 1; ellipsize = TextUtils.TruncateAt.END; setPadding(dp(8), 0, dp(8), 0)
        }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        head.addView(textButton(activity.getString(R.string.files_close), R.id.files_close) { dismiss() })
        root.addView(head)

        crumbs = LinearLayout(ctx).apply { id = R.id.files_path; orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
        crumbScroll = HorizontalScrollView(ctx).apply { isHorizontalScrollBarEnabled = false; addView(crumbs) }
        root.addView(crumbScroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))

        val actions = LinearLayout(ctx).apply { orientation = LinearLayout.HORIZONTAL }
        btnUp = textButton(activity.getString(R.string.files_up), R.id.files_up) { state.parentPath()?.let { host.listDir(it) } }
        actions.addView(btnUp)
        actions.addView(textButton(activity.getString(R.string.files_refresh), R.id.files_refresh) { host.listDir(state.path) })
        actions.addView(View(ctx), LinearLayout.LayoutParams(0, 1, 1f))
        actions.addView(textButton(activity.getString(R.string.files_upload), R.id.files_upload, filled = true) { host.pickUpload() })
        root.addView(actions)

        note = text(14f, R.color.muted).apply { id = R.id.files_note; setPadding(dp(12), dp(12), dp(12), dp(12)); visibility = View.GONE }
        root.addView(note)

        list = ListView(ctx).apply {
            id = R.id.files_list
            divider = ColorDrawable(color(R.color.divider)); dividerHeight = 1
            adapter = entriesAdapter
            setOnItemClickListener { _, _, pos, _ ->
                val e = state.entries.getOrNull(pos) ?: return@setOnItemClickListener
                val p = state.childPath(e.name)
                if (e.dir) host.listDir(p) else host.download(p, e.name)
            }
        }
        root.addView(list, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))

        xferHead = LinearLayout(ctx).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL; visibility = View.GONE }
        xferHead.addView(text(14f, R.color.muted, true).apply { text = activity.getString(R.string.files_transfers); setPadding(dp(8), 0, dp(8), 0) },
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        btnClear = textButton(activity.getString(R.string.files_clear), R.id.xfer_clear) { host.clearFinished() }
        xferHead.addView(btnClear)
        root.addView(xferHead)
        xferBox = LinearLayout(ctx).apply { id = R.id.files_xfers; orientation = LinearLayout.VERTICAL }
        xferScroll = ScrollView(ctx).apply { visibility = View.GONE; addView(xferBox) }
        root.addView(xferScroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 0.6f))
        return root
    }

    private val entriesAdapter = object : BaseAdapter() {
        override fun getCount() = state.entries.size
        override fun getItem(position: Int) = state.entries[position]
        override fun getItemId(position: Int) = position.toLong()
        override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
            val e = state.entries[position]
            val row = (convertView as? LinearLayout) ?: LinearLayout(ctx).apply {
                orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
                minimumHeight = dp(56); setPadding(dp(12), dp(4), dp(12), dp(4))
                addView(text(16f, R.color.on_surface).apply { maxLines = 2; ellipsize = TextUtils.TruncateAt.MIDDLE; tag = "n" },
                    LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
                addView(text(13f, R.color.muted).apply { tag = "s"; setPadding(dp(12), 0, 0, 0) })
            }
            val name = row.findViewWithTag<TextView>("n")
            name.text = if (e.dir) e.name + "/" else e.name
            name.setTypeface(null, if (e.dir) Typeface.BOLD else Typeface.NORMAL)
            row.findViewWithTag<TextView>("s").text = if (e.dir) "" else FilesState.formatSize(e.size)
            return row
        }
    }

    /** The folder: breadcrumb, buttons, the entries or the note that replaces them. */
    fun render() {
        if (!dialog.isShowing) return
        crumbs.removeAllViews()
        val cs = state.breadcrumb()
        cs.forEachIndexed { i, c ->
            if (i > 0) crumbs.addView(text(16f, R.color.muted).apply { text = "/"; gravity = Gravity.CENTER })
            val last = i == cs.size - 1
            crumbs.addView(text(15f, if (last) R.color.on_surface else R.color.brand_text, last).apply {
                text = c.label; gravity = Gravity.CENTER_VERTICAL; minHeight = dp(48); setPadding(dp(10), 0, dp(10), 0)
                if (!last) setOnClickListener { host.listDir(c.path) }
            })
        }
        crumbScroll.post { crumbScroll.fullScroll(View.FOCUS_RIGHT) }
        btnUp.isEnabled = state.parentPath() != null
        entriesAdapter.notifyDataSetChanged()
        val err = state.error
        val msg = when {
            err != null -> activity.getString(R.string.files_error, err)
            state.loading && state.entries.isEmpty() -> activity.getString(R.string.files_loading)
            state.entries.isEmpty() -> activity.getString(R.string.files_empty)
            else -> null
        }
        note.visibility = if (msg == null) View.GONE else View.VISIBLE
        note.text = msg ?: ""
        note.setTextColor(color(if (err != null) R.color.error_text else R.color.muted))
        renderTransfers()
    }

    /** The transfers: rows are updated in place so progress does not rebuild the list. */
    fun renderTransfers() {
        if (!dialog.isShowing) return
        val ts = state.transfers.values.toList()
        val want = ts.map { it.id }.toSet()
        for (id in rows.keys.toList()) if (id !in want) { xferBox.removeView(rows.remove(id)!!.box) }
        for (t in ts) {
            val r = rows.getOrPut(t.id) { newRow().also { xferBox.addView(it.box, 0) } }
            r.label.text = activity.getString(if (t.up) R.string.xfer_up else R.string.xfer_down) + "  " + t.name
            r.bar.progress = (t.fraction * 1000).toInt()
            r.bar.visibility = if (t.state == XferState.RUNNING) View.VISIBLE else View.GONE
            r.status.text = when (t.state) {
                XferState.RUNNING -> activity.getString(R.string.xfer_progress, FilesState.formatSize(t.bytes), FilesState.formatSize(t.size))
                XferState.DONE -> if (t.up) activity.getString(R.string.xfer_done_up, t.path.ifEmpty { "/" }) else activity.getString(R.string.xfer_done_down, FilesState.formatSize(t.size))
                XferState.CANCELLED -> activity.getString(R.string.xfer_cancelled)
                XferState.FAILED -> activity.getString(R.string.xfer_failed, t.error)
            }
            r.status.setTextColor(color(if (t.state == XferState.FAILED) R.color.error_text else R.color.muted))
            r.cancel.visibility = if (t.state == XferState.RUNNING) View.VISIBLE else View.GONE
            val saveable = t.state == XferState.DONE && !t.up
            r.save.visibility = if (saveable) View.VISIBLE else View.GONE
            r.share.visibility = if (saveable) View.VISIBLE else View.GONE
            r.cancel.setOnClickListener { host.cancelTransfer(t.id) }
            r.save.setOnClickListener { host.save(t) }
            r.share.setOnClickListener { host.share(t) }
        }
        val any = ts.isNotEmpty()
        xferHead.visibility = if (any) View.VISIBLE else View.GONE
        xferScroll.visibility = if (any) View.VISIBLE else View.GONE
        btnClear.isEnabled = ts.any { it.finished }
    }

    private fun newRow(): XferRow {
        val box = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL; setPadding(dp(12), dp(6), dp(12), dp(6)) }
        val top = LinearLayout(ctx).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
        val label = text(15f, R.color.on_surface).apply { maxLines = 2; ellipsize = TextUtils.TruncateAt.MIDDLE }
        top.addView(label, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        val cancel = textButton(activity.getString(R.string.xfer_cancel)) {}
        val save = textButton(activity.getString(R.string.xfer_save)) {}
        val share = textButton(activity.getString(R.string.xfer_share)) {}
        top.addView(cancel); top.addView(save); top.addView(share)
        box.addView(top)
        val bar = ProgressBar(ctx, null, android.R.attr.progressBarStyleHorizontal).apply { max = 1000 }
        box.addView(bar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(8)))
        val status = text(13f, R.color.muted).apply { setPadding(0, dp(4), 0, 0) }
        box.addView(status)
        return XferRow(box, label, status, bar, cancel, save, share)
    }
}
