package solutions.errant.horcrux

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.os.SystemClock
import android.view.MotionEvent
import android.view.View
import uniffi.horcrux_console_ffi.PadState
import kotlin.math.hypot
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * The on-screen gamepad (W3C standard mapping, the web client's layout:
 * triggers and bumpers on top, D-pad left, ABXY right, Back/Guide/Start at
 * the bottom centre, a stick in each lower corner). Multi-touch; a quick
 * tap on a stick presses it (L3/R3).
 */
class VirtualPadView(
    ctx: Context,
    private val tapMaxMs: () -> Long,
    private val index: () -> Int,
    private val send: (PadState) -> Unit,
) : View(ctx) {
    private class Ctl(val label: String, val button: Int, val stick: Int = -1) {
        val r = RectF()
        var down = false
    }

    private val ctls = listOf(
        Ctl("LT", 6), Ctl("LB", 4), Ctl("RT", 7), Ctl("RB", 5),
        Ctl("\u25b2", 12), Ctl("\u25bc", 13), Ctl("\u25c0", 14), Ctl("\u25b6", 15),
        Ctl("Y", 3), Ctl("A", 0), Ctl("X", 2), Ctl("B", 1),
        Ctl("Back", 8), Ctl("Guide", 16), Ctl("Start", 9),
        Ctl("", 10, 0), Ctl("", 11, 1),
    )
    private var buttons = 0
    private val axes = FloatArray(4)
    private val owner = HashMap<Int, Ctl>()
    private val stickDown = HashMap<Ctl, Long>()
    private val stickMoved = HashMap<Ctl, Boolean>()
    private val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.argb(70, 255, 255, 255) }
    private val on = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.argb(150, 199, 154, 58) }
    private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE; textAlign = Paint.Align.CENTER }
    var sent = 0L
        private set

    override fun onSizeChanged(w: Int, h: Int, ow: Int, oh: Int) {
        val u = min(w, h) / 100f
        val b = 11 * u
        fun at(c: Ctl, x: Float, y: Float, s: Float) = c.r.set(x, y, x + s, y + s)
        // shoulder buttons start below the console bar (which is drawn over this view)
        at(ctls[0], 0.02f * w, 0.09f * h, b); at(ctls[1], 0.02f * w, 0.20f * h, b)
        at(ctls[2], 0.98f * w - b, 0.09f * h, b); at(ctls[3], 0.98f * w - b, 0.20f * h, b)
        val dx = 0.04f * w; val dy = 0.30f * h
        at(ctls[4], dx + b, dy, b); at(ctls[5], dx + b, dy + 2 * b, b)
        at(ctls[6], dx, dy + b, b); at(ctls[7], dx + 2 * b, dy + b, b)
        val ax = 0.96f * w - 3 * b; val ay = 0.28f * h
        at(ctls[8], ax + b, ay, b); at(ctls[9], ax + b, ay + 2 * b, b)
        at(ctls[10], ax, ay + b, b); at(ctls[11], ax + 2 * b, ay + b, b)
        val sb = 0.8f * b
        at(ctls[12], w / 2f - 20 * u, h - 0.04f * h - sb, sb); at(ctls[13], w / 2f - 6 * u, h - 0.04f * h - sb, sb)
        at(ctls[14], w / 2f + 8 * u, h - 0.04f * h - sb, sb)
        val st = 26 * u
        at(ctls[15], 0.03f * w, h - 0.04f * h - st, st); at(ctls[16], 0.97f * w - st, h - 0.04f * h - st, st)
        text.textSize = 4 * u
    }

    override fun onDraw(c: Canvas) {
        for (k in ctls) {
            c.drawOval(k.r, if (k.down) on else fill)
            if (k.stick >= 0) {
                val rad = k.r.width() / 2
                val kx = k.r.centerX() + axes[k.stick * 2] * rad * 0.6f
                val ky = k.r.centerY() + axes[k.stick * 2 + 1] * rad * 0.6f
                c.drawCircle(kx, ky, rad * 0.35f, on)
            } else c.drawText(k.label, k.r.centerX(), k.r.centerY() + text.textSize / 3, text)
        }
    }

    private fun hit(x: Float, y: Float): Ctl? = ctls.firstOrNull { it.r.contains(x, y) }

    private fun push() {
        sent++
        val ax = { v: Float -> (v.coerceIn(-1f, 1f) * 32767).roundToInt().toShort() }
        send(PadState(index(), buttons, ax(axes[0]), ax(axes[1]), ax(axes[2]), ax(axes[3]),
            if (buttons and (1 shl 6) != 0) 255 else 0, if (buttons and (1 shl 7) != 0) 255 else 0))
    }

    private fun press(c: Ctl, down: Boolean) {
        if (c.down == down && c.stick < 0) return
        c.down = down
        if (c.stick < 0) {
            buttons = if (down) buttons or (1 shl c.button) else buttons and (1 shl c.button).inv()
            push()
        }
        invalidate()
    }

    private fun stick(c: Ctl, x: Float, y: Float) {
        val rad = c.r.width() / 2
        var dx = (x - c.r.centerX()) / rad; var dy = (y - c.r.centerY()) / rad
        val n = hypot(dx, dy)
        if (n > 1) { dx /= n; dy /= n }
        if (n > 0.2f) stickMoved[c] = true
        axes[c.stick * 2] = dx; axes[c.stick * 2 + 1] = dy
        push(); invalidate()
    }

    /** True when a control was under the touch (it is the pad's, not the screen's). */
    override fun onTouchEvent(e: MotionEvent): Boolean {
        val i = e.actionIndex
        val id = e.getPointerId(i)
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val c = hit(e.getX(i), e.getY(i)) ?: return e.actionMasked != MotionEvent.ACTION_DOWN
                owner[id] = c
                if (c.stick >= 0) {
                    c.down = true; stickDown[c] = SystemClock.uptimeMillis(); stickMoved[c] = false
                    stick(c, e.getX(i), e.getY(i))
                } else press(c, true)
            }
            MotionEvent.ACTION_MOVE -> for (p in 0 until e.pointerCount) {
                val c = owner[e.getPointerId(p)] ?: continue
                if (c.stick >= 0) stick(c, e.getX(p), e.getY(p))
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> {
                val all = e.actionMasked == MotionEvent.ACTION_CANCEL
                val ids = if (all) owner.keys.toList() else listOf(id)
                for (pid in ids) {
                    val c = owner.remove(pid) ?: continue
                    if (c.stick >= 0) {
                        c.down = false; axes[c.stick * 2] = 0f; axes[c.stick * 2 + 1] = 0f; push()
                        if (stickMoved[c] != true && SystemClock.uptimeMillis() - (stickDown[c] ?: 0) < tapMaxMs()) {
                            press(c, true); c.down = true
                            buttons = buttons or (1 shl c.button); push()
                            postDelayed({ buttons = buttons and (1 shl c.button).inv(); c.down = false; push(); invalidate() }, 60)
                        }
                        invalidate()
                    } else press(c, false)
                }
            }
        }
        return true
    }

    /** Centre of a button's control in view pixels (tests). */
    fun centerOf(button: Int): Pair<Int, Int>? = ctls.firstOrNull { it.button == button && it.stick < 0 }?.let { it.r.centerX().roundToInt() to it.r.centerY().roundToInt() }

    /** Release everything (pad hidden). */
    fun releaseAll() {
        if (buttons != 0 || axes.any { it != 0f }) {
            buttons = 0; axes.fill(0f); ctls.forEach { it.down = false }; owner.clear(); push(); invalidate()
        }
    }
}
