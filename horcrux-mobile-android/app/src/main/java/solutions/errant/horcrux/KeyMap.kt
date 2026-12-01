package solutions.errant.horcrux

import android.view.KeyEvent

/**
 * Android key codes of hardware keyboards (USB, Bluetooth, TV remotes'
 * keyboards) as W3C `KeyboardEvent.code` names, the console's key names
 * (the same table the web client gets from the browser).
 */
object KeyMap {
    private val map = HashMap<Int, String>().apply {
        for (i in 0 until 26) put(KeyEvent.KEYCODE_A + i, "Key" + ('A' + i))
        for (i in 0..9) put(KeyEvent.KEYCODE_0 + i, "Digit$i")
        for (i in 0..9) put(KeyEvent.KEYCODE_NUMPAD_0 + i, "Numpad$i")
        for (i in 1..12) put(KeyEvent.KEYCODE_F1 + i - 1, "F$i")
        put(KeyEvent.KEYCODE_ESCAPE, "Escape")
        put(KeyEvent.KEYCODE_TAB, "Tab")
        put(KeyEvent.KEYCODE_ENTER, "Enter")
        put(KeyEvent.KEYCODE_NUMPAD_ENTER, "NumpadEnter")
        put(KeyEvent.KEYCODE_SPACE, "Space")
        put(KeyEvent.KEYCODE_DEL, "Backspace")
        put(KeyEvent.KEYCODE_FORWARD_DEL, "Delete")
        put(KeyEvent.KEYCODE_INSERT, "Insert")
        put(KeyEvent.KEYCODE_MOVE_HOME, "Home")
        put(KeyEvent.KEYCODE_MOVE_END, "End")
        put(KeyEvent.KEYCODE_PAGE_UP, "PageUp")
        put(KeyEvent.KEYCODE_PAGE_DOWN, "PageDown")
        put(KeyEvent.KEYCODE_DPAD_LEFT, "ArrowLeft")
        put(KeyEvent.KEYCODE_DPAD_RIGHT, "ArrowRight")
        put(KeyEvent.KEYCODE_DPAD_UP, "ArrowUp")
        put(KeyEvent.KEYCODE_DPAD_DOWN, "ArrowDown")
        put(KeyEvent.KEYCODE_SHIFT_LEFT, "ShiftLeft")
        put(KeyEvent.KEYCODE_SHIFT_RIGHT, "ShiftRight")
        put(KeyEvent.KEYCODE_CTRL_LEFT, "ControlLeft")
        put(KeyEvent.KEYCODE_CTRL_RIGHT, "ControlRight")
        put(KeyEvent.KEYCODE_ALT_LEFT, "AltLeft")
        put(KeyEvent.KEYCODE_ALT_RIGHT, "AltRight")
        put(KeyEvent.KEYCODE_META_LEFT, "MetaLeft")
        put(KeyEvent.KEYCODE_META_RIGHT, "MetaRight")
        put(KeyEvent.KEYCODE_CAPS_LOCK, "CapsLock")
        put(KeyEvent.KEYCODE_NUM_LOCK, "NumLock")
        put(KeyEvent.KEYCODE_SCROLL_LOCK, "ScrollLock")
        put(KeyEvent.KEYCODE_SYSRQ, "PrintScreen")
        put(KeyEvent.KEYCODE_BREAK, "Pause")
        put(KeyEvent.KEYCODE_MENU, "ContextMenu")
        put(KeyEvent.KEYCODE_GRAVE, "Backquote")
        put(KeyEvent.KEYCODE_MINUS, "Minus")
        put(KeyEvent.KEYCODE_EQUALS, "Equal")
        put(KeyEvent.KEYCODE_LEFT_BRACKET, "BracketLeft")
        put(KeyEvent.KEYCODE_RIGHT_BRACKET, "BracketRight")
        put(KeyEvent.KEYCODE_BACKSLASH, "Backslash")
        put(KeyEvent.KEYCODE_SEMICOLON, "Semicolon")
        put(KeyEvent.KEYCODE_APOSTROPHE, "Quote")
        put(KeyEvent.KEYCODE_COMMA, "Comma")
        put(KeyEvent.KEYCODE_PERIOD, "Period")
        put(KeyEvent.KEYCODE_SLASH, "Slash")
        put(KeyEvent.KEYCODE_NUMPAD_ADD, "NumpadAdd")
        put(KeyEvent.KEYCODE_NUMPAD_SUBTRACT, "NumpadSubtract")
        put(KeyEvent.KEYCODE_NUMPAD_MULTIPLY, "NumpadMultiply")
        put(KeyEvent.KEYCODE_NUMPAD_DIVIDE, "NumpadDivide")
        put(KeyEvent.KEYCODE_NUMPAD_DOT, "NumpadDecimal")
    }

    /** The W3C code for a hardware key, or null (not a keyboard key). */
    fun code(keyCode: Int): String? = map[keyCode]

    /** Keys of the key bar (label, code), as in the web client. */
    val keyBar: List<Pair<String, String>> = buildList {
        addAll(
            listOf(
                "Esc" to "Escape", "Tab" to "Tab", "Ctrl" to "ControlLeft", "Alt" to "AltLeft",
                "Shift" to "ShiftLeft", "Win" to "MetaLeft", "\u2190" to "ArrowLeft",
                "\u2191" to "ArrowUp", "\u2193" to "ArrowDown", "\u2192" to "ArrowRight",
                "Home" to "Home", "End" to "End", "PgUp" to "PageUp", "PgDn" to "PageDown",
                "Ins" to "Insert", "Del" to "Delete", "\u232b" to "Backspace", "\u21b5" to "Enter",
            ),
        )
        for (i in 1..12) add("F$i" to "F$i")
        add("Ctrl+Alt+Del" to "cad")
    }

    val modifiers = setOf("ControlLeft", "AltLeft", "ShiftLeft", "MetaLeft")
}
