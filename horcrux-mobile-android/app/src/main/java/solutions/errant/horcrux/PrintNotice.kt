package solutions.errant.horcrux

import android.app.Activity
import android.graphics.drawable.GradientDrawable
import android.text.TextUtils
import android.view.ContextThemeWrapper
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import com.google.android.material.button.MaterialButton
import kotlin.math.min
import kotlin.math.roundToInt

/** What the print notice asks of the console screen. */
interface PrintHost {
    fun openPrint(job: PrintJob)
    fun printPrint(job: PrintJob)
    fun savePrint(job: PrintJob)
    fun dismissPrint(job: PrintJob)
}

/**
 * The notice shown over the console when the guest printed: the newest job,
 * with Open (a PDF viewer), Print (Android's print service), Save (document
 * picker) and Dismiss (deletes the file). Rebuilt from [FilesState.prints]
 * by [render], so it follows a light/dark or rotation change.
 */
class PrintNotice(private val activity: Activity, private val state: FilesState, private val host: PrintHost, private val maxWidthDp: Int) {
    private val ctx = ContextThemeWrapper(activity, R.style.Theme_Horcrux)
    private val dm = activity.resources.displayMetrics
    private fun dp(v: Int) = (v * dm.density).roundToInt()

    /** Add to the console's root layout (bottom centre); hidden while there is no job. */
    val view = FrameLayout(activity).apply { visibility = View.GONE }

    private fun button(label: String, id: Int, filled: Boolean, onClick: () -> Unit) =
        MaterialButton(ctx, null, if (filled) com.google.android.material.R.attr.materialButtonStyle else androidx.appcompat.R.attr.borderlessButtonStyle).apply {
            text = label; isAllCaps = false; minHeight = dp(48); minimumHeight = dp(48); minWidth = dp(64); minimumWidth = dp(64)
            insetTop = 0; insetBottom = 0; this.id = id
            setOnClickListener { onClick() }
        }

    fun render() {
        view.removeAllViews()
        val job = state.prints.lastOrNull()
        if (job == null) { view.visibility = View.GONE; return }
        view.visibility = View.VISIBLE
        val card = LinearLayout(ctx).apply {
            id = R.id.print_bar
            orientation = LinearLayout.VERTICAL
            setPadding(dp(12), dp(12), dp(12), dp(8))
            background = GradientDrawable().apply {
                setColor(activity.getColor(R.color.surface)); cornerRadius = dp(12).toFloat()
                setStroke(dp(1), activity.getColor(R.color.divider))
            }
            elevation = dp(6).toFloat()
        }
        val more = state.prints.size - 1
        card.addView(TextView(ctx).apply {
            id = R.id.print_text
            text = activity.getString(R.string.print_notice, job.name, FilesState.formatSize(job.size)) +
                if (more > 0) "\n" + activity.getString(R.string.print_more, more) else ""
            setTextColor(activity.getColor(R.color.on_surface)); textSize = 15f
            maxLines = 3; ellipsize = TextUtils.TruncateAt.MIDDLE
        })
        val buttons = LinearLayout(ctx).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.END }
        buttons.addView(button(activity.getString(R.string.print_dismiss), R.id.print_dismiss, false) { host.dismissPrint(job) })
        buttons.addView(button(activity.getString(R.string.print_save), R.id.print_save, false) { host.savePrint(job) })
        buttons.addView(button(activity.getString(R.string.print_open), R.id.print_open, false) { host.openPrint(job) })
        buttons.addView(button(activity.getString(R.string.print_print), R.id.print_print, true) { host.printPrint(job) })
        card.addView(HorizontalScrollView(ctx).apply { isHorizontalScrollBarEnabled = false; addView(buttons) })
        val w = min(dm.widthPixels - dp(16), dp(maxWidthDp))
        view.addView(card, FrameLayout.LayoutParams(w, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply { bottomMargin = dp(12) })
    }
}
