package solutions.errant.horcrux

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import uniffi.horcrux_console_ffi.PadState
import kotlin.math.roundToInt

/**
 * Physical gamepads (Bluetooth/USB; Android's standard gamepad key codes and
 * axes) as the `pad` channel's W3C standard mapping, one state per device
 * (index 0..3 in connection order).
 */
class PadInput(private val send: (PadState) -> Unit) {
    private class Dev(val index: Int) {
        var buttons = 0
        var lx = 0f; var ly = 0f; var rx = 0f; var ry = 0f
        var lt = 0f; var rt = 0f
        var hatX = 0f; var hatY = 0f
    }
    private val devs = LinkedHashMap<Int, Dev>()

    /** Indexes in use, so the virtual gamepad takes a free one. */
    fun usedIndexes(): Set<Int> = devs.values.map { it.index }.toSet()
    fun connected(): Boolean = devs.isNotEmpty()

    private fun dev(id: Int): Dev = devs.getOrPut(id) {
        val used = usedIndexes()
        Dev((0..3).firstOrNull { it !in used } ?: 3)
    }

    fun forget(deviceId: Int) {
        devs.remove(deviceId)
    }

    private fun bitOf(keyCode: Int): Int? = when (keyCode) {
        KeyEvent.KEYCODE_BUTTON_A -> 0
        KeyEvent.KEYCODE_BUTTON_B -> 1
        KeyEvent.KEYCODE_BUTTON_X -> 2
        KeyEvent.KEYCODE_BUTTON_Y -> 3
        KeyEvent.KEYCODE_BUTTON_L1 -> 4
        KeyEvent.KEYCODE_BUTTON_R1 -> 5
        KeyEvent.KEYCODE_BUTTON_L2 -> 6
        KeyEvent.KEYCODE_BUTTON_R2 -> 7
        KeyEvent.KEYCODE_BUTTON_SELECT, KeyEvent.KEYCODE_BACK -> 8
        KeyEvent.KEYCODE_BUTTON_START -> 9
        KeyEvent.KEYCODE_BUTTON_THUMBL -> 10
        KeyEvent.KEYCODE_BUTTON_THUMBR -> 11
        KeyEvent.KEYCODE_DPAD_UP -> 12
        KeyEvent.KEYCODE_DPAD_DOWN -> 13
        KeyEvent.KEYCODE_DPAD_LEFT -> 14
        KeyEvent.KEYCODE_DPAD_RIGHT -> 15
        KeyEvent.KEYCODE_BUTTON_MODE -> 16
        else -> null
    }

    /** A key event from a gamepad; true when it was the pad's. */
    fun onKey(e: KeyEvent): Boolean {
        if (!isPad(e.source)) return false
        val bit = bitOf(e.keyCode) ?: return false
        if (e.action != KeyEvent.ACTION_DOWN && e.action != KeyEvent.ACTION_UP) return true
        val d = dev(e.deviceId)
        val before = d.buttons
        d.buttons = if (e.action == KeyEvent.ACTION_DOWN) d.buttons or (1 shl bit) else d.buttons and (1 shl bit).inv()
        if (d.buttons != before) send(state(d))
        return true
    }

    /** Stick, trigger and hat motion; true when it was a pad's. */
    fun onMotion(e: MotionEvent): Boolean {
        if (e.source and InputDevice.SOURCE_JOYSTICK != InputDevice.SOURCE_JOYSTICK || e.action != MotionEvent.ACTION_MOVE) return false
        val d = dev(e.deviceId)
        val dz = { axis: Int ->
            val v = e.getAxisValue(axis)
            val r = e.device?.getMotionRange(axis, e.source)
            if (r != null && kotlin.math.abs(v) <= r.flat) 0f else v
        }
        d.lx = dz(MotionEvent.AXIS_X); d.ly = dz(MotionEvent.AXIS_Y)
        d.rx = dz(MotionEvent.AXIS_Z); d.ry = dz(MotionEvent.AXIS_RZ)
        d.lt = maxOf(e.getAxisValue(MotionEvent.AXIS_LTRIGGER), e.getAxisValue(MotionEvent.AXIS_BRAKE))
        d.rt = maxOf(e.getAxisValue(MotionEvent.AXIS_RTRIGGER), e.getAxisValue(MotionEvent.AXIS_GAS))
        // pads that report the D-pad as a hat
        val hx = e.getAxisValue(MotionEvent.AXIS_HAT_X); val hy = e.getAxisValue(MotionEvent.AXIS_HAT_Y)
        if (hx != d.hatX || hy != d.hatY) {
            d.hatX = hx; d.hatY = hy
            var b = d.buttons and ((1 shl 12) or (1 shl 13) or (1 shl 14) or (1 shl 15)).inv()
            if (hy < -0.5f) b = b or (1 shl 12)
            if (hy > 0.5f) b = b or (1 shl 13)
            if (hx < -0.5f) b = b or (1 shl 14)
            if (hx > 0.5f) b = b or (1 shl 15)
            d.buttons = b
        }
        send(state(d))
        return true
    }

    private fun axis(v: Float) = (v.coerceIn(-1f, 1f) * 32767f).roundToInt().toShort()
    private fun trig(v: Float) = (v.coerceIn(0f, 1f) * 255f).roundToInt()

    private fun state(d: Dev): PadState {
        var buttons = d.buttons
        // analog triggers also count as pressed buttons 6/7, like the web client
        if (d.lt > 0.5f) buttons = buttons or (1 shl 6)
        if (d.rt > 0.5f) buttons = buttons or (1 shl 7)
        return PadState(
            index = d.index, buttons = buttons, lx = axis(d.lx), ly = axis(d.ly),
            rx = axis(d.rx), ry = axis(d.ry), lt = maxOf(trig(d.lt), if (buttons and (1 shl 6) != 0) 255 else 0),
            rt = maxOf(trig(d.rt), if (buttons and (1 shl 7) != 0) 255 else 0),
        )
    }

    companion object {
        fun isPad(source: Int): Boolean =
            source and InputDevice.SOURCE_GAMEPAD == InputDevice.SOURCE_GAMEPAD ||
                source and InputDevice.SOURCE_JOYSTICK == InputDevice.SOURCE_JOYSTICK

        /** Whether any gamepad is attached now. */
        fun anyConnected(): Boolean = InputDevice.getDeviceIds().any { id ->
            InputDevice.getDevice(id)?.let { isPad(it.sources) && !it.isVirtual } == true
        }
    }
}
