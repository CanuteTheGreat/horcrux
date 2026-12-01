package solutions.errant.horcrux

import android.content.Context
import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager

/**
 * Invisible target of the on-screen keyboard. Text the keyboard commits is
 * typed into the guest as key codes; text it is still composing (keyboards
 * that ignore the no-suggestions hint) is typed and corrected as it changes,
 * by diffing it against what was typed before (the web client does the same
 * with its hidden textarea), so autocorrect replacing a word works too.
 */
class KeyInputView(
    ctx: Context,
    private val onText: (String) -> Unit,
    private val onBackspace: (Int) -> Unit,
    private val onKey: (KeyEvent) -> Boolean,
) : View(ctx) {
    var open = false
        private set

    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_ACTION_NONE
        return Conn()
    }

    private inner class Conn : BaseInputConnection(this, false) {
        private var composing = ""

        private fun replace(old: String, new: String) {
            var i = 0
            while (i < old.length && i < new.length && old[i] == new[i]) i++
            if (old.length > i) onBackspace(old.length - i)
            if (new.length > i) onText(new.substring(i))
        }

        override fun setComposingText(text: CharSequence, newCursorPosition: Int): Boolean {
            val t = text.toString()
            replace(composing, t)
            composing = t
            return true
        }

        override fun finishComposingText(): Boolean {
            composing = ""
            return true
        }

        override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
            replace(composing, text.toString())
            composing = ""
            return true
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            if (beforeLength > 0) onBackspace(beforeLength)
            return true
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean = onKey(event)
    }

    fun show() {
        open = true
        requestFocus()
        (context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager).showSoftInput(this, 0)
    }

    fun hide() {
        open = false
        (context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager).hideSoftInputFromWindow(windowToken, 0)
    }
}
