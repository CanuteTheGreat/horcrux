package solutions.errant.horcrux

import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Bundle
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.text.method.HideReturnsTransformationMethod
import android.text.method.PasswordTransformationMethod
import android.os.SystemClock
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.view.AccessibilityDelegateCompat
import androidx.core.view.accessibility.AccessibilityNodeInfoCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.google.android.material.button.MaterialButton
import com.google.android.material.progressindicator.LinearProgressIndicator
import com.google.android.material.textfield.TextInputEditText
import com.google.android.material.textfield.TextInputLayout
import uniffi.horcrux_console_ffi.ConsoleException
import uniffi.horcrux_console_ffi.FoundNode
import uniffi.horcrux_console_ffi.Node
import uniffi.horcrux_console_ffi.NodeConfig
import uniffi.horcrux_console_ffi.Vm
import uniffi.horcrux_console_ffi.parseConsoleLink
import uniffi.horcrux_console_ffi.resolveNode
import java.util.concurrent.Executors

/**
 * Sign-in screen: server address, username, password (labels that stay, plain-words help and
 * errors), saved servers, "Remember me" with the fingerprint, finding servers on the home
 * network; then the server's VMs that can use the Horcrux Console. Works with touch, keyboards,
 * TalkBack and a TV remote's D-pad. The look follows the web UI kit (light and dark).
 */
class MainActivity : AppCompatActivity() {
    private val io = Executors.newSingleThreadExecutor()
    private val scanIo = Executors.newSingleThreadExecutor()
    private lateinit var prefs: Prefs
    private lateinit var servers: ServerStore
    private lateinit var remember: Remember

    private lateinit var addressBox: TextInputLayout
    private lateinit var userBox: TextInputLayout
    private lateinit var passBox: TextInputLayout
    private lateinit var nodeIn: TextInputEditText
    private lateinit var userIn: TextInputEditText
    private lateinit var passIn: TextInputEditText
    private lateinit var rememberBox: CheckBox
    private lateinit var rememberHelp: TextView
    private lateinit var connectBtn: MaterialButton
    private lateinit var findBtn: MaterialButton
    private lateinit var status: TextView
    private lateinit var progress: LinearProgressIndicator
    private lateinit var vmBox: LinearLayout
    private lateinit var viewOnly: CheckBox
    private lateinit var serversSection: LinearLayout
    private lateinit var serversBox: LinearLayout
    private lateinit var foundSection: LinearLayout
    private lateinit var foundBox: LinearLayout
    private lateinit var formGroup: LinearLayout
    private lateinit var signedGroup: LinearLayout
    private lateinit var signedTitle: TextView
    private lateinit var outer: LinearLayout
    private lateinit var leftCol: LinearLayout
    private lateinit var formCol: LinearLayout
    private lateinit var bar: LinearLayout
    private var passVisible = false
    private var pendingVm: String? = null
    private var scanning = false
    private var signedInServer: String = ""
    private var signedInUser: String = ""
    private val suggested = HashMap<String, String>()

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()
    private fun color(id: Int) = ContextCompat.getColor(this, id)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        servers = ServerStore(this)
        remember = Remember(this)
        setContentView(build())
        androidx.core.view.WindowCompat.getInsetsController(window, window.decorView).let {
            val dark = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
            it.isAppearanceLightStatusBars = !dark; it.isAppearanceLightNavigationBars = !dark
        }
        arrange()
        refreshServers()
        setPasswordVisible(false)
        handleLink(intent)
        Connection.node?.let { signedInServer = prefs.node; signedInUser = prefs.user; showSignedIn(); listVms(it) }
    }

    // ------------------------------------------------------------------ layout

    private fun build(): View {
        val root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        // header: logo, name, one line saying what this is
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(8), 0, dp(12))
            addView(ImageView(this@MainActivity).apply {
                setImageResource(R.drawable.logo_mark)
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                background = GradientDrawable().apply { setColor(Color.BLACK); cornerRadius = dp(10).toFloat() }
            }, LinearLayout.LayoutParams(dp(48), dp(48)))
            addView(LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.VERTICAL; setPadding(dp(12), 0, 0, 0)
                addView(text(getString(R.string.app_name), 20f, bold = true).apply { ViewCompat.setAccessibilityHeading(this, true) })
                addView(text(getString(R.string.app_tagline), 13f, c = R.color.hx_muted))
            })
        }

        // saved servers
        serversBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        serversSection = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(text(getString(R.string.saved_servers), 12f, bold = true, c = R.color.hx_muted).apply { ViewCompat.setAccessibilityHeading(this, true); setPadding(0, dp(8), 0, dp(6)); isAllCaps = true })
            addView(serversBox)
        }

        // the form
        val (aBox, aIn) = field(R.string.address_label, R.string.address_help, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI, EditorInfo.IME_ACTION_NEXT, null)
        val (uBox, uIn) = field(R.string.user_label, null, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS, EditorInfo.IME_ACTION_NEXT, View.AUTOFILL_HINT_USERNAME)
        val (pBox, pIn) = field(R.string.password_label, null, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD, EditorInfo.IME_ACTION_DONE, View.AUTOFILL_HINT_PASSWORD)
        addressBox = aBox; userBox = uBox; passBox = pBox
        nodeIn = aIn.also { it.id = R.id.node; it.setText(prefs.node) }
        userIn = uIn.also { it.id = R.id.user; it.setText(prefs.user) }
        passIn = pIn.also { it.id = R.id.password }
        secureField(passIn)
        // the eye: show the password on purpose (off by default, off again after sign-in)
        passBox.endIconMode = TextInputLayout.END_ICON_CUSTOM
        passBox.setEndIconOnClickListener { setPasswordVisible(!passVisible) }
        // Next is explicit, so it never depends on the focus search order (saved-server cards, the eye)
        // Next / Done: a soft keyboard sends the IME action, a hardware Enter (and adb) arrives as a key event
        // with IME_NULL. Both do the same thing once (a keyboard may send both).
        var lastAct = 0L
        fun onEnter(f: EditText, imeAction: Int, go: () -> Unit) = f.setOnEditorActionListener { _, action, ev ->
            val isEnter = action == imeAction || (action == EditorInfo.IME_NULL && ev?.keyCode == KeyEvent.KEYCODE_ENTER)
            if (!isEnter) false
            else {
                val now = SystemClock.uptimeMillis()
                if ((ev == null || ev.action == KeyEvent.ACTION_UP) && now - lastAct > 400) { lastAct = now; go() }
                true
            }
        }
        onEnter(nodeIn, EditorInfo.IME_ACTION_NEXT) { userIn.requestFocus() }
        onEnter(userIn, EditorInfo.IME_ACTION_NEXT) { passIn.requestFocus() }
        onEnter(passIn, EditorInfo.IME_ACTION_DONE) { connect() }

        rememberBox = CheckBox(this).apply {
            id = R.id.remember
            text = getString(R.string.remember_me)
            textSize = 15f
            setTextColor(color(R.color.hx_text))
            minHeight = dp(48)
        }
        rememberHelp = text(getString(R.string.remember_help), 12f, c = R.color.hx_muted).apply { setPadding(dp(8), 0, 0, dp(4)) }
        val canRemember = remember.available()
        rememberBox.isEnabled = canRemember
        if (!canRemember) rememberHelp.text = getString(R.string.remember_unavailable)

        progress = LinearProgressIndicator(this).apply { isIndeterminate = true; visibility = View.GONE; setIndicatorColor(color(R.color.hx_accent)) }
        status = text("", 14f, c = R.color.hx_muted).apply {
            id = R.id.status; setTextIsSelectable(true); accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(dp(4), dp(8), dp(4), dp(8))
        }
        foundBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        foundSection = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL; visibility = View.GONE
            addView(text(getString(R.string.found_servers), 12f, bold = true, c = R.color.hx_muted).apply { ViewCompat.setAccessibilityHeading(this, true); setPadding(0, dp(8), 0, dp(6)); isAllCaps = true })
            addView(foundBox)
        }
        formGroup = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(addressBox, matchWrap(bottom = dp(8)))
            addView(userBox, matchWrap(bottom = dp(8)))
            addView(passBox, matchWrap(bottom = dp(4)))
            addView(rememberBox)
            addView(rememberHelp)
        }

        // after sign-in: who, view only, the VMs
        signedTitle = text("", 16f, bold = true).apply { ViewCompat.setAccessibilityHeading(this, true) }
        viewOnly = CheckBox(this).apply { id = R.id.view_only; setText(R.string.view_only_connect); setTextColor(color(R.color.hx_text)); minHeight = dp(48) }
        vmBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; id = R.id.vms }
        signedGroup = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL; visibility = View.GONE
            addView(signedTitle, matchWrap(bottom = dp(8)))
            addView(viewOnly)
            addView(vmBox)
        }

        val privacy = Button(this, null, android.R.attr.borderlessButtonStyle).apply {
            id = R.id.privacy; text = getString(R.string.privacy); setTextColor(color(R.color.hx_muted)); minHeight = dp(48)
            setOnClickListener {
                val url = getString(R.string.privacy_url)
                try { startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url))) } catch (_: ActivityNotFoundException) { say(url) }
            }
        }

        formCol = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(header)
            addView(formGroup)
            addView(progress, matchWrap(top = dp(4)))
            addView(status)
            addView(foundSection)
            addView(signedGroup)
            addView(privacy, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { gravity = Gravity.CENTER_HORIZONTAL })
        }
        leftCol = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        outer = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL; setPadding(dp(18), dp(6), dp(18), dp(10)) }
        val scroll = ScrollView(this).apply { isFillViewport = true; clipToPadding = false; addView(outer, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)) }

        // the buttons stay in view above the keyboard (the window resizes, the bar is outside the scroll)
        connectBtn = MaterialButton(this).apply {
            id = R.id.connect; text = getString(R.string.sign_in); textSize = 16f; isAllCaps = false
            minHeight = dp(52); cornerRadius = dp(12)
            setOnClickListener { connect() }
        }
        findBtn = MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle).apply {
            id = R.id.find_servers; text = getString(R.string.find_servers); isAllCaps = false; minHeight = dp(48); cornerRadius = dp(12)
            setTextColor(color(R.color.hx_accent_text)); strokeColor = ColorStateList.valueOf(color(R.color.hx_line))
            setOnClickListener { findServers() }
        }
        bar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL; gravity = Gravity.CENTER_HORIZONTAL
            setPadding(dp(18), dp(8), dp(18), dp(10))
            setBackgroundColor(color(R.color.hx_bg))
            addView(connectBtn)
        }
        root.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        root.addView(bar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
            val b = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime())
            v.setPadding(b.left, b.top, b.right, b.bottom)
            insets
        }
        return root
    }

    /** One column on a phone; saved servers beside the form on a tablet, an unfolded Fold or a TV. */
    private fun arrange() {
        val wide = resources.configuration.screenWidthDp >= 840
        outer.removeAllViews(); leftCol.removeAllViews()
        (serversSection.parent as? ViewGroup)?.removeView(serversSection)
        val formWidth = minOf(dp(480), resources.displayMetrics.widthPixels - dp(36))
        if (wide) {
            leftCol.addView(serversSection)
            outer.addView(leftCol, LinearLayout.LayoutParams(dp(320), ViewGroup.LayoutParams.WRAP_CONTENT).apply { rightMargin = dp(28) })
            outer.addView(formCol, LinearLayout.LayoutParams(dp(480), ViewGroup.LayoutParams.WRAP_CONTENT))
        } else {
            // header first, then the saved servers, then the form
            formCol.addView(serversSection, 1)
            outer.addView(formCol, LinearLayout.LayoutParams(formWidth, ViewGroup.LayoutParams.WRAP_CONTENT))
        }
        // large text on a small screen: the sign-in button alone stays in the bar, finding servers scrolls
        val big = resources.configuration.fontScale >= 1.3f || resources.configuration.screenHeightDp < 480
        (findBtn.parent as? ViewGroup)?.removeView(findBtn)
        if (big) formCol.addView(findBtn, formCol.indexOfChild(foundSection), matchWrap(top = dp(8), bottom = dp(8))) else bar.addView(findBtn)
        bar.getChildAt(0).layoutParams = LinearLayout.LayoutParams(formWidth, ViewGroup.LayoutParams.WRAP_CONTENT)
        if (!big) bar.getChildAt(1).layoutParams = LinearLayout.LayoutParams(formWidth, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = dp(8) }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        arrange()
    }

    private fun text(s: String, sp: Float, bold: Boolean = false, c: Int = R.color.hx_text) = TextView(this).apply {
        text = s; textSize = sp; setTextColor(color(c))
        if (bold) setTypeface(typeface, Typeface.BOLD)
    }

    private fun matchWrap(top: Int = 0, bottom: Int = 0) =
        LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { topMargin = top; bottomMargin = bottom }

    /**
     * A labelled field. The label stays above the box once something is typed (Material outlined
     * text field), so a filled-in form still says what each box is. Single line FIRST, the input type
     * after: setSingleLine() installs its own transformation method and would otherwise replace
     * the password masking (0.1.3 showed the password in clear text because of this order).
     */
    private fun field(label: Int, helper: Int?, type: Int, ime: Int, autofill: String?): Pair<TextInputLayout, TextInputEditText> {
        val box = TextInputLayout(this, null, com.google.android.material.R.attr.textInputOutlinedStyle).apply {
            hint = getString(label)
            if (helper != null) { isHelperTextEnabled = true; helperText = getString(helper) }
            boxBackgroundColor = color(R.color.hx_panel)
            setBoxCornerRadii(dp(10).toFloat(), dp(10).toFloat(), dp(10).toFloat(), dp(10).toFloat())
        }
        val et = TextInputEditText(box.context).apply {
            isSingleLine = true; inputType = type; imeOptions = ime
            minHeight = dp(56)
            setPadding(paddingLeft, dp(18), paddingRight, dp(14))   // a 56 dp box: the eye button inside it is a 48 dp target too
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_YES
            if (autofill != null) setAutofillHints(autofill)
        }
        box.addView(et, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        return box to et
    }

    /**
     * A secret field: never saved in the instance state, never offered to the keyboard's learning or
     * suggestions, and the window is FLAG_SECURE (no screenshot, blank app-switcher card) only while
     * something is typed in it.
     */
    private fun secureField(f: TextInputEditText) {
        f.isSaveEnabled = false
        f.typeface = Typeface.DEFAULT   // a password input type brings a monospace font: label and dots look like the other fields
        f.imeOptions = f.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        f.inputType = f.inputType or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        // The Material text box lends its EditText an accessibility delegate that hands the RAW text to every
        // accessibility service (it showed the typed password to uiautomator while the screen showed dots).
        // Wrap it: while the password is hidden, the node carries bullets, never the password.
        val inner = ViewCompat.getAccessibilityDelegate(f)
        ViewCompat.setAccessibilityDelegate(f, object : AccessibilityDelegateCompat() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfoCompat) {
                if (inner != null) inner.onInitializeAccessibilityNodeInfo(host, info) else super.onInitializeAccessibilityNodeInfo(host, info)
                val n = f.text?.length ?: 0
                if (!passVisible && n > 0) info.text = "\u2022".repeat(n)
                info.isPassword = !passVisible
            }
            override fun onInitializeAccessibilityEvent(host: View, event: AccessibilityEvent) {
                if (inner != null) inner.onInitializeAccessibilityEvent(host, event) else super.onInitializeAccessibilityEvent(host, event)
                if (!passVisible) { event.text.clear(); event.beforeText = null }
            }
            override fun onPopulateAccessibilityEvent(host: View, event: AccessibilityEvent) {
                if (inner != null) inner.onPopulateAccessibilityEvent(host, event) else super.onPopulateAccessibilityEvent(host, event)
                if (!passVisible) { event.text.clear(); event.beforeText = null }
            }
        })
        f.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
            override fun onTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
            override fun afterTextChanged(s: Editable?) {
                if (s.isNullOrEmpty()) window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
                else window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
        })
    }

    /** The eye button: show the password on purpose; the default is masked. */
    private fun setPasswordVisible(visible: Boolean) {
        passVisible = visible
        val a = passIn.selectionStart; val b = passIn.selectionEnd
        val base = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        passIn.inputType = base or if (visible) InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD else InputType.TYPE_TEXT_VARIATION_PASSWORD
        passIn.transformationMethod = if (visible) HideReturnsTransformationMethod.getInstance() else PasswordTransformationMethod.getInstance()
        if (a >= 0 && b >= 0) passIn.setSelection(a, b)
        passIn.typeface = Typeface.DEFAULT   // a password input type brings a monospace font, the label should look like the others
        passBox.endIconDrawable = ContextCompat.getDrawable(this, if (visible) R.drawable.ic_eye_off else R.drawable.ic_eye)
        passBox.setEndIconContentDescription(getString(if (visible) R.string.hide_password_desc else R.string.show_password_desc))
        passIn.sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)   // services re-read the node (bullets <-> text)
    }

    /** Leaving the screen (home, app switcher, a dialog): the password is hidden again before the system takes its snapshot. */
    override fun onPause() {
        if (passVisible) setPasswordVisible(false)
        super.onPause()
    }

    override fun onStop() {
        setPasswordVisible(false)
        super.onStop()
    }

    // ------------------------------------------------------------------ messages

    private fun say(msg: String, error: Boolean = false) {
        status.text = msg
        status.background = if (error) GradientDrawable().apply { setColor(color(R.color.hx_err_bg)); cornerRadius = dp(10).toFloat() } else null
        status.setTextColor(color(if (error) R.color.hx_err_text else R.color.hx_muted))
    }

    private fun busy(on: Boolean) {
        progress.visibility = if (on) View.VISIBLE else View.GONE
        connectBtn.isEnabled = !on
        connectBtn.text = getString(if (on) R.string.signing_in else R.string.sign_in)
    }

    /** What went wrong, in words a person understands. */
    private fun plain(e: ConsoleException, address: String): String = when (classify(e.why)) {
        Problem.UNREACHABLE -> getString(R.string.err_unreachable, displayHost(address))
        Problem.WRONG_LOGIN -> getString(R.string.err_wrong_login)
        Problem.NOT_ALLOWED -> getString(R.string.err_not_allowed)
        Problem.TOO_MANY -> getString(R.string.err_too_many)
        Problem.OTHER -> getString(R.string.err_other, e.why)
    }

    // ------------------------------------------------------------------ saved servers, discovery

    private fun refreshServers() {
        serversBox.removeAllViews()
        val l = servers.all()
        serversSection.visibility = if (l.isEmpty() || signedGroup.visibility == View.VISIBLE) View.GONE else View.VISIBLE
        for (s in l) {
            val fp = s.remember && remember.has(s.address, s.user)
            val row = card()
            row.contentDescription = getString(R.string.saved_card_desc, s.shortName, s.user, if (fp) getString(R.string.saved_card_fp_desc) else "")
            row.setOnClickListener { pick(s) }
            row.addView(badge(s.shortName))
            row.addView(LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL; setPadding(dp(12), 0, dp(8), 0)
                addView(text(s.shortName, 15f, bold = true).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
                addView(text(s.user + if (fp) " · " + getString(R.string.saved_fingerprint) else "", 12.5f, c = R.color.hx_muted).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
            }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            row.addView(TextView(this).apply {
                text = "×"; textSize = 22f; gravity = Gravity.CENTER; setTextColor(color(R.color.hx_muted))
                minWidth = dp(48); minHeight = dp(48)
                contentDescription = getString(R.string.saved_forget) + " " + s.shortName
                isClickable = true; isFocusable = true
                setOnClickListener { confirmForget(s) }
            })
            serversBox.addView(row, matchWrap(bottom = dp(8)))
        }
    }

    private fun card() = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
        setPadding(dp(12), dp(6), dp(4), dp(6)); minimumHeight = dp(56)
        background = GradientDrawable().apply { setColor(color(R.color.hx_panel)); setStroke(dp(1), color(R.color.hx_line)); cornerRadius = dp(12).toFloat() }
        isClickable = true; isFocusable = true
    }

    private fun badge(name: String) = TextView(this).apply {
        text = name.firstOrNull { it.isLetterOrDigit() }?.uppercase() ?: "H"
        textSize = 16f; gravity = Gravity.CENTER; setTextColor(color(R.color.hx_accent_text))
        setTypeface(typeface, Typeface.BOLD)
        background = GradientDrawable().apply { setColor(color(R.color.hx_bg)); cornerRadius = dp(9).toFloat() }
        layoutParams = LinearLayout.LayoutParams(dp(36), dp(36))
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    private fun confirmForget(s: SavedServer) {
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.saved_forget_title, s.shortName))
            .setMessage(R.string.saved_forget_body)
            .setPositiveButton(R.string.saved_forget) { _, _ -> remember.forget(s.address, s.user); servers.forget(s); refreshServers() }
            .setNegativeButton(R.string.cancel, null)
            .show()
    }

    /** A saved server: fill in the sign-in; with a remembered password, the fingerprint signs in. */
    private fun pick(s: SavedServer) {
        nodeIn.setText(s.address); userIn.setText(s.user); passIn.setText("")
        rememberBox.isChecked = s.remember && remember.has(s.address, s.user)
        if (rememberBox.isChecked) {
            remember.load(this, s.address, s.user, getString(R.string.unlock_title, s.shortName)) { pw ->
                if (pw != null) { passIn.setText(pw); connect(fromFingerprint = true) } else focusPassword()
            }
        } else focusPassword()
    }

    private fun focusPassword() {
        passIn.requestFocus()
        (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).showSoftInput(passIn, 0)
    }

    private fun findServers() {
        if (scanning) return
        val local = Discovery.localPrefix(this)
        if (local == null) { say(getString(R.string.found_no_wifi)); return }
        val (prefix, self) = local
        scanning = true
        findBtn.isEnabled = false
        progress.visibility = View.VISIBLE
        foundBox.removeAllViews(); foundSection.visibility = View.GONE
        say(getString(R.string.finding_servers, "$prefix.x"))
        var count = 0
        scanIo.execute {
            Discovery.scan(prefix, self, { isDestroyed }) { f -> runOnUiThread { count++; addFound(f) } }
            runOnUiThread {
                scanning = false; findBtn.isEnabled = true; progress.visibility = View.GONE
                say(if (count == 0) getString(R.string.found_none, "$prefix.x") else "")
            }
        }
    }

    private fun addFound(f: FoundNode) {
        foundSection.visibility = View.VISIBLE
        val row = card()
        row.contentDescription = getString(R.string.found_card_desc, displayHost(f.address), f.version)
        row.setOnClickListener { nodeIn.setText(f.address); userIn.requestFocus() }
        row.addView(badge(displayHost(f.address)))
        row.addView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL; setPadding(dp(12), 0, dp(8), 0)
            addView(text(displayHost(f.address), 15f, bold = true).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
            addView(text("Horcrux " + f.version, 12.5f, c = R.color.hx_muted).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
        }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        row.addView(text(getString(R.string.found_use), 13f, bold = true, c = R.color.hx_accent_text).apply { setPadding(dp(8), 0, dp(12), 0); importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
        foundBox.addView(row, matchWrap(bottom = dp(8)))
    }

    // ------------------------------------------------------------------ sign in

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleLink(intent)
    }

    /** `horcrux-console://host:port/vm?profile=&user=` from the web UI. */
    private fun handleLink(i: Intent?) {
        val url = i?.dataString ?: return
        try {
            val l = parseConsoleLink(url)
            if (l.node != nodeIn.text.toString().trim()) Connection.node = null
            nodeIn.setText(l.node)
            l.user?.let { userIn.setText(it) }
            // a profile named in the link is that VM's choice from now on
            l.profile?.takeIf { it.isNotEmpty() }?.let { prefs.setVmProfile(l.node, l.vm, it) }
            pendingVm = l.vm
            signedInServer = l.node
            val n = Connection.node
            if (n != null) open(l.vm) else {
                say(getString(R.string.log_in_to_open, l.vm, displayHost(l.node)))
                passIn.requestFocus()
            }
        } catch (e: ConsoleException) {
            say(e.why, error = true)
        }
    }

    private fun config(node: String, user: String) = NodeConfig(
        node = node, user = user, certSha256 = prefs.trusted(node), caPem = byteArrayOf(),
        connectTimeoutMs = prefs.connectTimeoutMs,
    )

    private fun connect(fromFingerprint: Boolean = false) {
        // as typed: "10.0.0.5", "host:8006", "https://host" ... the shared core makes the address
        // (https unless http was typed; no port: 8006, then 443) and the field then shows it
        val typed = nodeIn.text.toString().trim()
        val user = userIn.text.toString().trim()
        val password = passIn.text.toString()
        addressBox.error = null; userBox.error = null; passBox.error = null
        when {
            typed.isEmpty() -> { addressBox.error = getString(R.string.err_need_address); nodeIn.requestFocus(); return }
            user.isEmpty() -> { userBox.error = getString(R.string.err_need_user); userIn.requestFocus(); return }
            password.isEmpty() -> { passBox.error = getString(R.string.err_need_password); passIn.requestFocus(); return }
        }
        prefs.user = user
        busy(true)
        // the VM list comes next: the keyboard would cover it
        (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).hideSoftInputFromWindow(passIn.windowToken, 0)
        say(getString(R.string.logging_in, displayHost(typed)))
        vmBox.removeAllViews()
        io.execute {
            var node = typed
            try {
                node = resolveNode(typed, prefs.connectTimeoutMs)
                runOnUiThread { prefs.node = node; nodeIn.setText(node) }
                val cfg = config(node, user)
                val n = retrying(onRetry = { i, why ->
                    runOnUiThread { say(getString(R.string.login_retrying, displayHost(node), i + 1, 4, if (classify(why) == Problem.UNREACHABLE) "no answer" else "no luck")) }
                }) { Node.login(cfg, password) }
                Connection.node = n; Connection.config = cfg
                runOnUiThread {
                    busy(false); setPasswordVisible(false); say("")
                    finishSignIn(node, user, password, fromFingerprint)
                    passIn.setText("")
                    signedInServer = node; signedInUser = user
                    showSignedIn(); listVms(n)
                }
            } catch (e: ConsoleException.Untrusted) {
                runOnUiThread {
                    busy(false)
                    askTrust(nodeIn.text.toString().trim(), e)
                }
            } catch (e: ConsoleException) {
                runOnUiThread {
                    busy(false)
                    say(plain(e, node), error = true)
                    // a network failure after the retries: say so and offer another try
                    if (classify(e.why) == Problem.UNREACHABLE) {
                        vmBox.addView(Button(this).apply {
                            id = R.id.retry
                            text = getString(R.string.retry)
                            minimumHeight = dp(48)
                            setOnClickListener { connect() }
                        })
                    }
                }
            }
        }
    }

    /** After a good sign-in: the server joins the saved list; "Remember me" keeps the password behind the fingerprint. */
    private fun finishSignIn(node: String, user: String, password: String, fromFingerprint: Boolean) {
        val wants = rememberBox.isChecked && remember.available()
        if (wants && !fromFingerprint) {
            remember.save(this, node, user, password) { ok -> servers.save(SavedServer(node, user, ok)); refreshServers() }
        } else if (wants) {
            servers.save(SavedServer(node, user, true))
        } else {
            remember.forget(node, user)
            servers.save(SavedServer(node, user, false))
        }
        refreshServers()
    }

    private fun askTrust(node: String, e: ConsoleException.Untrusted) {
        val known = prefs.trusted(node).isNotEmpty()
        val fp = e.fingerprint.chunked(2).joinToString(":")
        val body = getString(if (known) R.string.trust_changed else R.string.trust_new, displayHost(node))
        val dlg = AlertDialog.Builder(this)
            .setTitle(R.string.trust_title)
            .setMessage(body)
            .setPositiveButton(R.string.trust) { _, _ -> prefs.trust(node, e.fingerprint); connect() }
            .setNegativeButton(R.string.cancel, null)
            .setNeutralButton(R.string.trust_details, null)
            .create()
        dlg.show()
        // Details shows the certificate's SHA-256 under the plain words, without closing the dialog
        dlg.getButton(AlertDialog.BUTTON_NEUTRAL).setOnClickListener {
            dlg.setMessage(body + "\n\n" + getString(R.string.trust_fingerprint, fp) + "\n\n" + e.reason)
            it.visibility = View.GONE
        }
    }

    // ------------------------------------------------------------------ the VMs

    private fun showSignedIn() {
        formGroup.visibility = View.GONE; bar.visibility = View.GONE
        serversSection.visibility = View.GONE; foundSection.visibility = View.GONE
        signedGroup.visibility = View.VISIBLE
        signedTitle.text = getString(R.string.vms_title, displayHost(signedInServer), signedInUser)
    }

    private fun showSignedOut() {
        Connection.node = null
        vmBox.removeAllViews(); signedGroup.visibility = View.GONE
        formGroup.visibility = View.VISIBLE; bar.visibility = View.VISIBLE
        refreshServers(); say("")
    }

    private fun listVms(n: Node) {
        io.execute {
            try {
                val l = n.consoleVms()
                runOnUiThread { showVms(l.vms, l.hidden) }
            } catch (e: ConsoleException) {
                runOnUiThread { say(e.why, error = true) }
            }
        }
    }

    private fun profileName(p: String) = getString(when (p) { "gaming" -> R.string.mode_gaming; "console" -> R.string.mode_console; else -> R.string.mode_desktop })

    /** The way a VM opens: the user's choice for it, else what the server's data says fits the guest. */
    private fun profileFor(vm: Vm): String = prefs.vmProfile(signedInServer, vm.id) ?: vm.suggestedProfile.ifEmpty { "desktop" }

    private fun showVms(vms: List<Vm>, hidden: Int) {
        vmBox.removeAllViews()
        say(if (vms.isEmpty()) getString(R.string.no_vms) else "")
        viewOnly.visibility = if (vms.isEmpty()) View.GONE else View.VISIBLE
        for (vm in vms) {
            suggested[vm.id] = vm.suggestedProfile.ifEmpty { "desktop" }
            val row = card()
            val mode = profileFor(vm)
            row.setOnClickListener { open(vm.id) }
            row.contentDescription = vm.name + ", " + getString(R.string.vm_opens_as, profileName(mode))
            row.addView(LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL; setPadding(dp(8), 0, dp(8), 0)
                addView(text(vm.name, 16f, bold = true).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
                addView(text(getString(R.string.vm_opens_as, profileName(mode)), 12.5f, c = R.color.hx_muted).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
            }, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            row.addView(TextView(this).apply {
                text = getString(R.string.sessions); textSize = 13f; gravity = Gravity.CENTER; setTextColor(color(R.color.hx_accent_text))
                minWidth = dp(48); minHeight = dp(48); setPadding(dp(8), 0, dp(8), 0)
                isClickable = true; isFocusable = true
                contentDescription = getString(R.string.sessions) + " " + vm.name
                setOnClickListener { Connection.node?.let { showSessions(it, vm.id, vm.name, io) } }
            })
            row.addView(TextView(this).apply {
                text = "⋮"; textSize = 22f; gravity = Gravity.CENTER; setTextColor(color(R.color.hx_muted))
                minWidth = dp(48); minHeight = dp(48)
                isClickable = true; isFocusable = true
                contentDescription = getString(R.string.vm_options, vm.name)
                setOnClickListener { chooseMode(vm) }
            })
            vmBox.addView(row, matchWrap(bottom = dp(8)))
        }
        if (hidden > 0) vmBox.addView(text(getString(R.string.vms_hidden, hidden), 13f, c = R.color.hx_muted).apply { setPadding(dp(4), dp(4), dp(4), dp(8)) })
        vmBox.addView(Button(this).apply { text = getString(R.string.refresh); minHeight = dp(48); setOnClickListener { Connection.node?.let { listVms(it) } } })
        vmBox.addView(Button(this, null, android.R.attr.borderlessButtonStyle).apply {
            text = getString(R.string.sign_out); minHeight = dp(48)
            setOnClickListener { showSignedOut() }
        })
        vmBox.getChildAt(0)?.requestFocus()
        pendingVm?.let { p -> pendingVm = null; if (vms.any { it.id == p }) open(p) }
    }

    /** "How to show this VM": automatic, or one of the three ways, each said in what it is good for. */
    private fun chooseMode(vm: Vm) {
        val auto = vm.suggestedProfile.ifEmpty { "desktop" }
        val items = arrayOf(
            getString(R.string.mode_auto, profileName(auto)),
            getString(R.string.mode_desktop) + " — " + getString(R.string.mode_desktop_help),
            getString(R.string.mode_gaming) + " — " + getString(R.string.mode_gaming_help),
            getString(R.string.mode_console) + " — " + getString(R.string.mode_console_help),
        )
        val keys = arrayOf<String?>(null, "desktop", "gaming", "console")
        val cur = keys.indexOf(prefs.vmProfile(signedInServer, vm.id))
        AlertDialog.Builder(this)
            .setTitle(getString(R.string.vm_options_title, vm.name))
            .setSingleChoiceItems(items, cur.coerceAtLeast(0)) { d, which ->
                prefs.setVmProfile(signedInServer, vm.id, keys[which]); d.dismiss(); Connection.node?.let { listVms(it) }
            }
            .setNegativeButton(R.string.cancel, null)
            .show()
    }

    private fun open(vm: String) {
        // the user's choice for this VM, else what the server's data says fits it (the VM list's "Opens as")
        val profile = prefs.vmProfile(signedInServer, vm) ?: suggested[vm] ?: ""
        startActivity(Intent(this, ConsoleActivity::class.java).putExtra("vm", vm).putExtra("profile", profile)
            .putExtra("viewOnly", viewOnly.isChecked))
    }

    override fun onDestroy() {
        io.shutdown(); scanIo.shutdown()
        super.onDestroy()
    }
}
