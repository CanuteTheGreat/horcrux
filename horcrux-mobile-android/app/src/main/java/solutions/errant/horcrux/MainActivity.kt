package solutions.errant.horcrux

import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.text.method.HideReturnsTransformationMethod
import android.text.method.PasswordTransformationMethod
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import uniffi.horcrux_console_ffi.ConsoleException
import uniffi.horcrux_console_ffi.Node
import uniffi.horcrux_console_ffi.NodeConfig
import uniffi.horcrux_console_ffi.Vm
import uniffi.horcrux_console_ffi.parseConsoleLink
import uniffi.horcrux_console_ffi.resolveNode
import java.util.concurrent.Executors

/**
 * Connection screen: node, user, password, certificate trust, then the
 * node's VMs that can use the Horcrux Console. Works with touch, keyboards
 * and a TV remote's D-pad (plain focusable views in one column).
 */
class MainActivity : AppCompatActivity() {
    private val io = Executors.newSingleThreadExecutor()
    private lateinit var prefs: Prefs
    private lateinit var nodeIn: EditText
    private lateinit var userIn: EditText
    private lateinit var passIn: EditText
    private lateinit var profiles: RadioGroup
    private lateinit var connectBtn: Button
    private lateinit var status: TextView
    private lateinit var vmBox: LinearLayout
    private lateinit var viewOnly: CheckBox
    private lateinit var showPass: Button
    private var passVisible = false
    private var pendingVm: String? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        val pad = (16 * resources.displayMetrics.density).toInt()
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad, pad, pad)
        }
        col.addView(TextView(this).apply {
            text = getString(R.string.app_name)
            textSize = 24f
            setTextColor(getColor(R.color.brand_text))
            setPadding(0, 0, 0, pad)
        })
        nodeIn = edit(R.string.node_hint, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI).also { it.id = R.id.node; it.setText(prefs.node) }
        userIn = edit(R.string.user_hint, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS).also { it.id = R.id.user; it.setText(prefs.user) }
        passIn = edit(R.string.password_hint, InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD).also { it.id = R.id.password }
        secureField(passIn)
        col.addView(nodeIn); col.addView(userIn)
        // password + a Show/Hide button (off by default, off again after sign-in)
        col.addView(LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(passIn, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            showPass = Button(this@MainActivity, null, android.R.attr.borderlessButtonStyle).apply {
                id = R.id.show_password
                minimumHeight = (48 * resources.displayMetrics.density).toInt()
                setOnClickListener { setPasswordVisible(!passVisible) }
            }
            addView(showPass)
        })
        setPasswordVisible(false)
        col.addView(TextView(this).apply { text = getString(R.string.profile); setPadding(0, pad / 2, 0, 0) })
        profiles = RadioGroup(this).apply { orientation = RadioGroup.HORIZONTAL }
        for ((name, label) in listOf("desktop" to R.string.profile_desktop, "gaming" to R.string.profile_gaming, "console" to R.string.profile_console)) {
            profiles.addView(RadioButton(this).apply {
                text = getString(label); tag = name; id = View.generateViewId()
                isChecked = name == (prefs.profile.ifEmpty { "desktop" })
            })
        }
        col.addView(profiles)
        connectBtn = Button(this).apply { id = R.id.connect; text = getString(R.string.connect); setOnClickListener { connect() } }
        col.addView(connectBtn)
        status = TextView(this).apply { id = R.id.status; setPadding(0, pad / 2, 0, pad / 2); setTextIsSelectable(true) }
        col.addView(status)
        vmBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; id = R.id.vms }
        viewOnly = CheckBox(this).apply { id = R.id.view_only; setText(R.string.view_only_connect); visibility = View.GONE }
        col.addView(viewOnly)
        col.addView(vmBox)
        // Play policy: the privacy policy is reachable from inside the app (TVs without a browser get the address)
        col.addView(Button(this, null, android.R.attr.borderlessButtonStyle).apply {
            id = R.id.privacy; text = getString(R.string.privacy)
            setOnClickListener {
                val url = getString(R.string.privacy_url)
                try { startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url))) } catch (_: ActivityNotFoundException) { status.text = url }
            }
        })
        val scroll = ScrollView(this).apply { addView(col); isFillViewport = true }
        ViewCompat.setOnApplyWindowInsetsListener(scroll) { v, insets ->
            val b = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime())
            v.setPadding(b.left, b.top, b.right, b.bottom)
            insets
        }
        setContentView(scroll)
        handleLink(intent)
        Connection.node?.let { listVms(it) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleLink(intent)
    }

    private fun edit(hint: Int, type: Int) = EditText(this).apply {
        // Single line FIRST, the input type after: setSingleLine() installs its own
        // transformation method and would otherwise replace the password masking
        // (0.1.3 showed the password in clear text because of this order).
        this.hint = getString(hint); isSingleLine = true; inputType = type
        layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
    }

    /**
     * A secret field: never saved in the instance state, never offered to the
     * keyboard's learning or suggestions, and the window is FLAG_SECURE (no
     * screenshot, blank app-switcher thumbnail) only while something is typed in it.
     */
    private fun secureField(f: EditText) {
        f.isSaveEnabled = false
        f.imeOptions = f.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        f.inputType = f.inputType or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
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
        showPass.text = getString(if (visible) R.string.hide_password else R.string.show_password)
        showPass.contentDescription = getString(if (visible) R.string.hide_password_desc else R.string.show_password_desc)
    }

    override fun onStop() {
        setPasswordVisible(false)
        super.onStop()
    }

    /** `horcrux-console://host:port/vm?profile=&user=` from the web UI. */
    private fun handleLink(i: Intent?) {
        val url = i?.dataString ?: return
        try {
            val l = parseConsoleLink(url)
            if (l.node != nodeIn.text.toString().trim()) Connection.node = null
            nodeIn.setText(l.node)
            l.user?.let { userIn.setText(it) }
            l.profile?.let { p -> for (k in 0 until profiles.childCount) (profiles.getChildAt(k) as RadioButton).let { if (it.tag == p) it.isChecked = true } }
            pendingVm = l.vm
            val n = Connection.node
            if (n != null) open(l.vm) else {
                status.text = getString(R.string.log_in_to_open, l.vm, l.node)
                passIn.requestFocus()
            }
        } catch (e: ConsoleException) {
            status.text = e.why
        }
    }

    private fun profile(): String = profiles.findViewById<RadioButton>(profiles.checkedRadioButtonId)?.tag as? String ?: "desktop"

    private fun config(node: String, user: String) = NodeConfig(
        node = node, user = user, certSha256 = prefs.trusted(node), caPem = byteArrayOf(),
        connectTimeoutMs = prefs.connectTimeoutMs,
    )

    private fun connect() {
        // as typed: "10.0.0.5", "host:8006", "https://host" ... the shared core makes the address
        // (https unless http was typed; no port: 8006, then 443) and the field then shows it
        val typed = nodeIn.text.toString().trim()
        val user = userIn.text.toString().trim()
        val password = passIn.text.toString()
        prefs.user = user; prefs.profile = profile()
        connectBtn.isEnabled = false
        // the VM list comes next: the keyboard would cover it
        (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).hideSoftInputFromWindow(passIn.windowToken, 0)
        status.text = getString(R.string.logging_in, typed)
        vmBox.removeAllViews()
        viewOnly.visibility = View.GONE
        io.execute {
            try {
                val node = resolveNode(typed, prefs.connectTimeoutMs.toLong())
                runOnUiThread { prefs.node = node; nodeIn.setText(node) }
                val cfg = config(node, user)
                val n = retrying(onRetry = { i, why ->
                    runOnUiThread { status.text = getString(R.string.login_retrying, node, i + 1, 4, why) }
                }) { Node.login(cfg, password) }
                Connection.node = n; Connection.config = cfg
                runOnUiThread { connectBtn.isEnabled = true; setPasswordVisible(false); passIn.setText(""); listVms(n) }
            } catch (e: ConsoleException.Untrusted) {
                runOnUiThread {
                    connectBtn.isEnabled = true
                    val node = nodeIn.text.toString().trim()
                    AlertDialog.Builder(this)
                        .setTitle(R.string.trust_title)
                        .setMessage(getString(R.string.trust_body, e.reason, e.fingerprint.chunked(2).joinToString(":")))
                        .setPositiveButton(R.string.trust) { _, _ -> prefs.trust(node, e.fingerprint); connect() }
                        .setNegativeButton(R.string.cancel, null)
                        .show()
                    status.text = e.why
                }
            } catch (e: ConsoleException) {
                runOnUiThread {
                    connectBtn.isEnabled = true
                    status.text = e.why
                    // a network failure after the retries: say so and offer another try
                    if (e.isTransient()) {
                        vmBox.removeAllViews()
                        vmBox.addView(Button(this).apply {
                            id = R.id.retry
                            text = getString(R.string.retry)
                            minimumHeight = (48 * resources.displayMetrics.density).toInt()
                            setOnClickListener { connect() }
                        })
                    }
                }
            }
        }
    }

    private fun listVms(n: Node) {
        io.execute {
            try {
                val l = n.consoleVms()
                runOnUiThread { showVms(l.vms, l.hidden) }
            } catch (e: ConsoleException) {
                runOnUiThread { status.text = e.why }
            }
        }
    }

    private fun showVms(vms: List<Vm>, hidden: Int) {
        vmBox.removeAllViews()
        status.text = if (vms.isEmpty()) getString(R.string.no_vms) else getString(R.string.vms_title, prefs.node)
        viewOnly.visibility = if (vms.isEmpty()) View.GONE else View.VISIBLE
        for (vm in vms) {
            val row = LinearLayout(this)
            row.addView(Button(this).apply {
                text = vm.name; tag = vm.id; contentDescription = "vm-${vm.id}"
                gravity = Gravity.START or Gravity.CENTER_VERTICAL
                setOnClickListener { open(vm.id) }
            }, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            row.addView(Button(this).apply {
                setText(R.string.sessions)
                contentDescription = "sessions-${vm.id}"
                setOnClickListener { Connection.node?.let { showSessions(it, vm.id, vm.name, io) } }
            })
            vmBox.addView(row)
        }
        if (hidden > 0) vmBox.addView(TextView(this).apply { text = getString(R.string.vms_hidden, hidden) })
        vmBox.addView(Button(this).apply { text = getString(R.string.refresh); setOnClickListener { Connection.node?.let { listVms(it) } } })
        vmBox.addView(Button(this).apply {
            text = getString(R.string.log_out)
            setOnClickListener { Connection.node = null; vmBox.removeAllViews(); viewOnly.visibility = View.GONE; status.text = "" }
        })
        vmBox.getChildAt(0)?.requestFocus()
        pendingVm?.let { p -> pendingVm = null; if (vms.any { it.id == p }) open(p) }
    }

    private fun open(vm: String) {
        prefs.profile = profile()
        startActivity(Intent(this, ConsoleActivity::class.java).putExtra("vm", vm).putExtra("profile", profile())
            .putExtra("viewOnly", viewOnly.isChecked))
    }

    override fun onDestroy() {
        io.shutdown()
        super.onDestroy()
    }
}
