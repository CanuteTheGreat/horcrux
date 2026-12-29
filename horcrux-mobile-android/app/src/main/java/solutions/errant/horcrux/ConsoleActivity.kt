package solutions.errant.horcrux

import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.Intent
import android.content.IntentFilter
import android.net.Uri
import android.provider.OpenableColumns
import android.print.PrintManager
import android.webkit.MimeTypeMap
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import java.io.File
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyEvent
import android.view.PixelCopy
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import org.json.JSONObject
import uniffi.horcrux_console_ffi.ConsoleException
import uniffi.horcrux_console_ffi.ConsoleListener
import uniffi.horcrux_console_ffi.MobileSettings
import uniffi.horcrux_console_ffi.Node
import uniffi.horcrux_console_ffi.NodeConfig
import uniffi.horcrux_console_ffi.PadState
import uniffi.horcrux_console_ffi.Session
import uniffi.horcrux_console_ffi.Touch
import uniffi.horcrux_console_ffi.TouchAction
import java.util.concurrent.Executors
import kotlin.math.roundToInt

/**
 * The console: the guest screen (hardware H.264 decode into a SurfaceView),
 * its audio, and input from touch (the web client's gesture model, in the
 * shared Rust core), the on-screen keyboard and key bar, the on-screen
 * gamepad, physical gamepads, keyboards and mice. Behaviour values come from
 * the node (`hello.mobile`); the user's own switches are remembered.
 */
class ConsoleActivity : AppCompatActivity(), SurfaceHolder.Callback {
    private val io = Executors.newSingleThreadExecutor()
    private val ui = Handler(Looper.getMainLooper())
    private lateinit var prefs: Prefs
    private lateinit var root: FrameLayout
    /** The window: label bar and question box above `root` (the guest's area), the frame as this view's colour and padding. */
    private lateinit var outer: LinearLayout
    private lateinit var trustBar: TextView
    private lateinit var askBox: LinearLayout
    private lateinit var askText: TextView
    private lateinit var askPreview: TextView
    private lateinit var askAllow: Button
    private lateinit var askDeny: Button
    private var frameInfo = FrameInfo.NONE
    /** a notice in the question box (only the owner may answer), shown until OK */
    private var askNotice: String? = null
    private lateinit var screenBox: FrameLayout
    private lateinit var surfaceView: SurfaceView
    private lateinit var cursorView: View
    /** opaque black over the guest's area while the picture is hidden (an invisible SurfaceView would be destroyed, ending the session) */
    private lateinit var hiddenCover: View
    private lateinit var msg: TextView
    private var retryBtn: Button? = null
    /// "REC": the node records this session (the VM's setting); always shown then
    private lateinit var recLabel: TextView
    private lateinit var viewOnlyLabel: TextView
    private lateinit var toolbar: LinearLayout
    private lateinit var keybarScroll: HorizontalScrollView
    private lateinit var kbd: KeyInputView
    private lateinit var vpad: VirtualPadView
    private lateinit var btnMode: Button
    private lateinit var btnPad: Button
    private lateinit var btnSaver: Button
    private lateinit var btnFit: Button
    private lateinit var btnFiles: Button
    private val modBtns = HashMap<String, Button>()
    // files, drives and the guest printer (C5)
    private lateinit var files: FilesState
    private lateinit var printNotice: PrintNotice
    private var sheet: FilesSheet? = null
    private val fileExec = Executors.newSingleThreadExecutor()
    private val upCopies = HashMap<Int, File>()
    private var filesSetup = false
    /** away in a picker, the print service or a viewer: the session stays, only the picture is re-attached */
    private var externalUi = false
    private var xferRender = false
    private var pendingSave: File? = null
    private var pendingSaveName = ""
    private var hookRx: BroadcastReceiver? = null
    private val pickUploads = registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris -> if (uris.isNotEmpty()) uploadUris(uris) }
    private val saveAny = registerForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri -> finishSave(uri) }
    private val savePdf = registerForActivityResult(ActivityResultContracts.CreateDocument("application/pdf")) { uri -> finishSave(uri) }

    private var lastResize: Pair<Int, Int>? = null
    @Volatile private var session: Session? = null
    private var sessionNode: Node? = null
    @Volatile private var touch: Touch? = null
    private var settings: MobileSettings? = null
    private var hello: JSONObject? = null
    private var decoder: VideoDecoder? = null
    private var audio: AudioPlayer? = null
    private val pads = PadInput { s -> padSend(s) }
    private var guestW = 0
    private var guestH = 0
    private var started = false
    private var closed = false
    private var vm = ""
    private var profile = ""
    private val modState = HashMap<String, String>() // code -> once | locked
    private var limitsSent: String? = null
    private var metered = false
    private var tv = false
    @Volatile private var keyAt = 0L
    private val latencies = ArrayList<Double>()
    private var typed = 0
    private var gestures = 0
    private var netCb: ConnectivityManager.NetworkCallback? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        vm = intent.getStringExtra("vm") ?: ""
        profile = intent.getStringExtra("profile") ?: prefs.profile
        if (BuildConfig.AUTOTEST_HOOKS) {
            for (k in listOf("vpad", "touchMode", "dataSaver")) intent.getStringExtra(k)?.let { prefs.setChoice(k, it) }
            if (intent.hasExtra("audio")) prefs.audio = intent.getBooleanExtra("audio", true)
        }
        tv = (resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK) == Configuration.UI_MODE_TYPE_TELEVISION
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        WindowInsetsControllerCompat(window, window.decorView).apply {
            hide(WindowInsetsCompat.Type.systemBars())
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }
        // nothing of an earlier run's transfers stays in the cache
        File(cacheDir, FILES_DIR).deleteRecursively()
        files = FilesState(prefs.filesShowHidden)
        buildViews()
        watchNetwork()
        if (BuildConfig.AUTOTEST_HOOKS) registerHooks()
        // Back (gesture, remote, key): close the keyboard first, then ask before leaving
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (kbd.open) setKeyboard(false) else confirmLeave()
            }
        })
    }

    // ---------------------------------------------------------------- views
    private fun dp(v: Int) = (v * resources.displayMetrics.density).roundToInt()

    private fun barButton(label: String, onClick: () -> Unit) = Button(this).apply {
        text = label; isAllCaps = false; minWidth = 0; minimumWidth = 0
        setPadding(dp(10), 0, dp(10), 0); textSize = 13f
        setTextColor(getColor(R.color.on_bar))
        background = GradientDrawable().apply { setColor(Color.argb(60, 255, 255, 255)); cornerRadius = dp(6).toFloat() }
        layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, dp(36)).apply { marginEnd = dp(6) }
        // Only a TV remote moves focus through the bar (MENU shows it). On a
        // phone or tablet the bar is touched; a focusable button would take
        // focus at the first hardware key (leaving touch mode) and keep every
        // following key of a Bluetooth/USB keyboard from the guest.
        isFocusable = tv
        setOnClickListener { onClick() }
    }

    private fun buildViews() {
        root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }
        screenBox = FrameLayout(this).apply { id = R.id.screen; clipChildren = true; setBackgroundColor(Color.BLACK) }
        surfaceView = SurfaceView(this).apply { holder.addCallback(this@ConsoleActivity) }
        screenBox.addView(surfaceView, FrameLayout.LayoutParams(1, 1))
        cursorView = View(this).apply {
            background = GradientDrawable().apply { shape = GradientDrawable.OVAL; setColor(Color.WHITE); setStroke(dp(2), Color.BLACK) }
            visibility = View.GONE
        }
        screenBox.addView(cursorView, FrameLayout.LayoutParams(dp(14), dp(14)))
        hiddenCover = View(this).apply { setBackgroundColor(Color.BLACK); visibility = View.GONE; isClickable = true }
        screenBox.addView(hiddenCover, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        root.addView(screenBox, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        screenBox.setOnTouchListener { _, e -> onScreenTouch(e) }
        screenBox.setOnGenericMotionListener { _, e -> onScreenGeneric(e) }
        screenBox.addOnLayoutChangeListener { _, l, t, r, b, ol, ot, or, ob ->
            if (r - l != or - ol || b - t != ob - ot) { apply(touch?.setView((r - l).toDouble(), (b - t).toDouble())); layoutSurface(); scheduleResize() }
        }
        screenBox.setOnCapturedPointerListener { _, e -> onCapturedPointer(e) }

        vpad = VirtualPadView(this, { (settings?.tapMaxMs ?: 250).toLong() }, ::virtualIndex) { s -> padSend(s) }
        vpad.id = R.id.vpad; vpad.visibility = View.GONE
        root.addView(vpad, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))

        msg = TextView(this).apply {
            setTextColor(Color.WHITE); textSize = 16f; gravity = Gravity.CENTER
            setPadding(dp(24), dp(24), dp(24), dp(24))
            text = getString(R.string.connecting, vm)
        }
        root.addView(msg, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER))

        toolbar = LinearLayout(this).apply {
            id = R.id.toolbar; orientation = LinearLayout.HORIZONTAL; gravity = Gravity.END
            setPadding(dp(6), dp(6), dp(6), dp(6))
        }
        toolbar.addView(barButton(getString(R.string.kbd)) { setKeyboard(!kbd.open) })
        btnMode = barButton(getString(R.string.mode_touch)) { toggleMode() }.also { toolbar.addView(it) }
        btnPad = barButton(getString(R.string.pad)) { setChoiceAndShowPad(vpad.visibility != View.VISIBLE) }.also { toolbar.addView(it) }
        btnSaver = barButton(getString(R.string.saver)) { prefs.setChoice("dataSaver", if (saverOn().first) "off" else "on"); applySaver() }.also { toolbar.addView(it) }
        btnFit = barButton(getString(R.string.fit)) { apply(touch?.setZoom(1.0, 0.0, 0.0)) }.also { toolbar.addView(it); it.visibility = View.GONE }
        btnFiles = barButton(getString(R.string.files)) { openFiles() }.also { it.id = R.id.files; toolbar.addView(it) }
        toolbar.addView(barButton(getString(R.string.paste)) { pasteToGuest() }.apply { id = R.id.paste })
        recLabel = TextView(this).apply {
            text = getString(R.string.rec)
            contentDescription = getString(R.string.rec_desc)
            setTextColor(0xFFF85149.toInt())
            setTypeface(typeface, android.graphics.Typeface.BOLD)
            gravity = Gravity.CENTER_VERTICAL
            setPadding(16, 0, 16, 0)
        }
        toolbar.addView(recLabel, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT))
        viewOnlyLabel = TextView(this).apply {
            setText(R.string.console_view_only)
            setPadding(dp(6), 0, dp(6), 0)
            setTextColor(getColor(R.color.on_bar))
            gravity = Gravity.CENTER_VERTICAL
        }
        toolbar.addView(viewOnlyLabel, LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.MATCH_PARENT))
        toolbar.addView(barButton(getString(R.string.sessions)) {
            sessionNode?.let { showSessions(it, vm, vm, io) }
        }.apply { id = R.id.sessions })
        toolbar.addView(barButton(getString(R.string.close)) { leave() })
        for (i in 0 until toolbar.childCount) toolbar.getChildAt(i).visibility = if (i == toolbar.childCount - 1) View.VISIBLE else View.GONE
        // more buttons than a phone is wide: the bar scrolls sideways instead of clipping
        val toolbarScroll = HorizontalScrollView(this).apply { isHorizontalScrollBarEnabled = false; addView(toolbar) }
        root.addView(toolbarScroll, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.END))
        if (tv) toolbar.visibility = View.GONE

        val keybar = LinearLayout(this).apply { id = R.id.keybar; orientation = LinearLayout.HORIZONTAL; setPadding(dp(4), dp(4), dp(4), dp(4)) }
        for ((label, code) in KeyMap.keyBar) {
            val b = barButton(label) { keyBar(code) }
            b.tag = "kb-$code"
            if (code in KeyMap.modifiers) modBtns[code] = b
            keybar.addView(b)
        }
        keybarScroll = HorizontalScrollView(this).apply { addView(keybar); setBackgroundColor(getColor(R.color.bar)); visibility = View.GONE }
        root.addView(keybarScroll, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM))

        printNotice = PrintNotice(this, files, printHost, prefs.filesSheetMaxDp)
        root.addView(printNotice.view, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM))

        kbd = KeyInputView(this, { t -> typeText(t) }, { n -> repeat(n) { tapKey("Backspace") } }, { e -> softKey(e) })
        kbd.id = R.id.kbd
        root.addView(kbd, FrameLayout.LayoutParams(1, 1))

        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
            val bars = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
            (keybarScroll.layoutParams as FrameLayout.LayoutParams).bottomMargin = ime.bottom
            keybarScroll.requestLayout()
            toolbar.setPadding(dp(6) + bars.left, dp(6) + bars.top, dp(6) + bars.right, dp(6))
            insets
        }
        // The window: [label bar][question box][guest area]. The frame is this container's own colour and padding, so the picture can
        // only be laid out inside it; the bar and the box are siblings above the guest area, not children of it.
        outer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setBackgroundColor(Color.BLACK) }
        trustBar = TextView(this).apply {
            id = R.id.trust_bar; visibility = View.GONE; gravity = Gravity.CENTER_VERTICAL
            textSize = 15f; setTypeface(typeface, android.graphics.Typeface.BOLD); setPadding(dp(8), 0, dp(8), 0)
            maxLines = 1; isFocusable = false
        }
        outer.addView(trustBar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(BAR_DP)))
        askBox = LinearLayout(this).apply {
            id = R.id.ask_box; orientation = LinearLayout.VERTICAL; visibility = View.GONE; setPadding(dp(8), dp(4), dp(8), dp(4))
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_YES
        }
        askText = TextView(this).apply { id = R.id.ask_text; textSize = 15f; setTextColor(Color.WHITE) }
        askPreview = TextView(this).apply {
            typeface = android.graphics.Typeface.MONOSPACE; textSize = 12f; maxLines = 3
            setPadding(dp(4), dp(2), dp(4), dp(2)); setBackgroundColor(0xFF101010.toInt()); setTextColor(0xFFE0E0E0.toInt())
        }
        val askButtons = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.END }
        askDeny = Button(this).apply { id = R.id.ask_deny; text = getString(R.string.ask_deny); isAllCaps = false; minimumHeight = dp(44) }
        askAllow = Button(this).apply { id = R.id.ask_allow; text = getString(R.string.ask_allow); isAllCaps = false; minimumHeight = dp(44) }
        askButtons.addView(askDeny); askButtons.addView(askAllow)
        askBox.addView(askText); askBox.addView(askPreview); askBox.addView(askButtons)
        outer.addView(askBox, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        outer.addView(root, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        setContentView(outer)
    }

    // ---------------------------------------------------- frame, label, questions
    /** Draw (or clear) the node's frame and label, and show or hide the picture. Called once the session is open. */
    private fun applyFrame(f: FrameInfo) {
        frameInfo = f
        val b = if (f.draws) dp(BORDER_DP) else 0
        outer.setPadding(b, 0, b, b)
        outer.setBackgroundColor(if (f.draws) f.bg else Color.BLACK)
        trustBar.visibility = if (f.draws) View.VISIBLE else View.GONE
        trustBar.text = f.barText()
        trustBar.setBackgroundColor(f.bg); trustBar.setTextColor(f.fg)
        trustBar.contentDescription = if (f.draws) "Domain label ${f.text}, colour ${f.colour}, ${f.name}" else null
        // the picture: never shown without a good record
        hiddenCover.visibility = if (f.hidePicture) View.VISIBLE else View.GONE
        cursorView.visibility = View.GONE
        if (f.hidePicture) { msg.visibility = View.VISIBLE; msg.text = getString(R.string.picture_hidden) }
        Log.i(TAG, "frame: ${f.barText()} hidden=${f.hidePicture}")
    }

    private fun pictureHidden() = frameInfo.hidePicture

    /** The label the question names ("WORK (work)"). */
    private fun askWho() = if (frameInfo.draws) "${frameInfo.text} (${frameInfo.name})" else "this VM"

    private fun renderAsks() {
        val n = askNotice
        if (n != null) {
            askText.text = n; askPreview.visibility = View.GONE; askDeny.visibility = View.GONE
            askAllow.text = getString(R.string.ask_ok); askAllow.setOnClickListener { askNotice = null; renderAsks() }
            askBox.visibility = View.VISIBLE
            return
        }
        val q = session?.let { AskItem.parseAll(it.asksJson(askWho())) } ?: emptyList()
        val a = q.firstOrNull()
        if (a == null) { askBox.visibility = View.GONE; return }
        askText.text = a.sentence + if (q.size > 1) "  (${q.size - 1} more)" else ""
        askPreview.visibility = if (a.preview.isEmpty()) View.GONE else View.VISIBLE
        askPreview.text = a.preview
        askDeny.visibility = View.VISIBLE
        askAllow.text = getString(R.string.ask_allow)
        askAllow.setOnClickListener { answerAsk(a, true) }
        askDeny.setOnClickListener { answerAsk(a, false) }
        askBox.visibility = View.VISIBLE
        // questions run out by themselves: look again
        ui.removeCallbacks(askTick); ui.postDelayed(askTick, 5000)
    }

    private val askTick = Runnable { if (!closed) renderAsks() }

    private fun answerAsk(a: AskItem, allow: Boolean) {
        val node = sessionNode ?: return
        val s = session ?: return
        s.askDone(a.id)
        renderAsks()
        io.execute {
            val r = try { node.answerAsk(vm, a.id, allow) } catch (e: Exception) { "failed:${e.message}" }
            val note = AskResult.notice(r, node.onlyOwnerText())
            Log.i(TAG, "ask ${a.id.take(8)} ${if (allow) "allow" else "deny"} -> $r")
            if (note != null) ui.post { askNotice = note; renderAsks() }
        }
    }

    // -------------------------------------------------------------- session
    override fun surfaceCreated(holder: SurfaceHolder) {
        if (!started) { started = true; start() }
        else if (session != null && decoder == null && !closed) {
            // back from a picker, the print service or a viewer: a new surface for the same session
            decoder = newDecoder(holder.surface)
            session?.keyframe()
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}
    override fun surfaceDestroyed(holder: SurfaceHolder) {
        if (externalUi && session != null) {
            decoder?.close(); decoder = null
            return
        }
        if (!isFinishing) finish()
        // the app went to the background: end the session (the node frees it)
        finishSession("")
    }

    private fun start() {
        decoder = newDecoder(surfaceView.holder.surface)
        if (prefs.audio) audio = AudioPlayer()
        openSession()
    }

    /**
     * Log in (when needed) and open the session. The user always sees where it is
     * ("Connecting ...", "... trying again (n of 3)") and, if the node cannot be reached,
     * the reason with a Retry button: never a blank screen that waits for ever.
     */
    private fun openSession() {
        io.execute {
            try {
                val node = Connection.node ?: autotestLogin() ?: throw ConsoleException.Failed("Not logged in")
                val s = retrying(attempts = 3, onRetry = { i, why ->
                    Log.w(TAG, "open attempt $i failed: $why")
                    ui.post { msg.visibility = View.VISIBLE; msg.text = getString(R.string.open_retrying, vm, i + 1, 3, why) }
                }) {
                    if (intent.getBooleanExtra("viewOnly", false)) node.openViewOnly(vm, profile, prefs.audio, listener)
                    else node.open(vm, profile, prefs.audio, listener)
                }
                ui.post {
                    if (closed || isFinishing || isDestroyed) {
                        s.end()
                        s.close()
                    } else {
                        sessionNode = node
                        session = s
                        applyFrame(FrameInfo.parse(s.frameJson()))
                        Log.i(TAG, "session ${s.id()} path ${s.path()}")
                        if (hello != null) toolbar.findViewById<View>(R.id.sessions).visibility = View.VISIBLE
                        setupFiles()
                        scheduleResize()
                    }
                }
            } catch (e: ConsoleException) {
                ui.post { openFailed(e) }
            }
        }
    }

    private fun openFailed(e: ConsoleException) {
        if (!e.isTransient()) { showClosed(e.why); return }
        // the node did not answer: say why and offer another try (Back leaves)
        Log.i(TAG, "open failed: ${e.why}")
        msg.visibility = View.VISIBLE
        msg.text = getString(R.string.open_failed, vm, e.why)
        val b = retryBtn ?: Button(this).apply {
            id = R.id.retry
            text = getString(R.string.retry)
            minimumHeight = dp(48)
            setOnClickListener {
                visibility = View.GONE
                msg.text = getString(R.string.connecting, vm)
                openSession()
            }
            retryBtn = this
            root.addView(this, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_HORIZONTAL or Gravity.BOTTOM).apply { bottomMargin = dp(96) })
        }
        b.visibility = View.VISIBLE
    }

    private fun newDecoder(surface: android.view.Surface) =
        VideoDecoder(surface, { w, h -> ui.post { onGuestSize(w, h) } }, { us -> onFrame(us) }, { session?.keyframe() },
            { stalled -> ui.post { if (stalled && !isFinishing) Toast.makeText(this, R.string.picture_stalled, Toast.LENGTH_LONG).show() } })

    /** CI emulator e2e only (-PautotestHooks=true): log in from the intent. */
    private fun autotestLogin(): Node? {
        if (!BuildConfig.AUTOTEST_HOOKS) return null
        val node = intent.getStringExtra("node") ?: return null
        val cfg = NodeConfig(node, intent.getStringExtra("user") ?: "", intent.getStringExtra("cert_sha256") ?: "", byteArrayOf(), prefs.connectTimeoutMs)
        val pw = intent.getStringExtra("password") ?: ""
        // The same retry as the login screen: on a CPU-starved CI runner the first connect after
        // boot can fail at once ("error sending request"). Each retry is logged for the e2e.
        val n = retrying(onRetry = { i, why -> Log.w(TAG, "autotest login attempt $i failed: $why") }) {
            try {
                Node.login(cfg, pw)
            } catch (e: ConsoleException.Untrusted) {
                if (!intent.getBooleanExtra("autotrust", false)) throw e
                Node.login(cfg.copy(certSha256 = e.fingerprint), pw)
            }
        }
        Connection.node = n
        return n
    }

    private val listener = object : ConsoleListener {
        override fun onConnected() { ui.post { if (!pictureHidden()) { msg.text = ""; msg.visibility = View.GONE } } }
        override fun onVideo(accessUnit: ByteArray) { if (!frameInfo.hidePicture) decoder?.feed(accessUnit) }
        override fun onAudio(packet: ByteArray) { audio?.feed(packet) }
        override fun onCtl(json: String) {
            val m = try { JSONObject(json) } catch (_: Exception) { return }
            when (m.optString("t")) {
                "hello" -> ui.post { onHello(m, json) }
                "asks" -> ui.post { renderAsks() }
                // the guest's node failed or the guest moved: the core
                // re-establishes the session on its new node by itself
                "reconnecting" -> ui.post {
                    msg.visibility = View.VISIBLE
                    msg.text = getString(R.string.reconnecting, m.optString("reason"))
                }
                "resumed" -> ui.post { msg.text = ""; msg.visibility = View.GONE }
            }
        }
        override fun onCursor(json: String) {
            val m = try { JSONObject(json) } catch (_: Exception) { return }
            if (m.has("x") && m.has("y")) touch?.setGuestCursor(m.optDouble("x"), m.optDouble("y"))
        }
        override fun onClip(text: String) {
            if (frameInfo.hidePicture) return
            ui.post {
                (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).setPrimaryClip(ClipData.newPlainText("guest", text))
            }
        }
        override fun onFiles(json: String) { ui.post { onFilesEvent(json) } }
        override fun onClosed(reason: String) { ui.post { showClosed(reason) } }
    }

    private fun onHello(m: JSONObject, json: String) {
        hello = m
        lastResize = null
        try {
            val t = Touch.fromHello(json)
            touch = t
            settings = t.settings()
            prefs.choice("touchMode")?.let { t.setTrackpad(it == "trackpad") }
            apply(t.setView(screenBox.width.toDouble(), screenBox.height.toDouble()))
            if (guestW > 0) apply(t.setGuest(guestW.toDouble(), guestH.toDouble()))
        } catch (e: ConsoleException) {
            touch = null; settings = null
            Toast.makeText(this, R.string.no_touch_settings, Toast.LENGTH_LONG).show()
        }
        val input = m.optBoolean("input", true)
        val touchUi = settings != null && !tv
        for (i in 0 until toolbar.childCount) {
            val v = toolbar.getChildAt(i)
            v.visibility = when (v) {
                btnFit -> View.GONE
                viewOnlyLabel -> if (input) View.GONE else View.VISIBLE
                recLabel -> if (m.optBoolean("recording", false)) View.VISIBLE else View.GONE
                toolbar.findViewById<View>(R.id.sessions) -> if (sessionNode != null) View.VISIBLE else View.GONE
                toolbar.findViewById<View>(R.id.paste) -> if (input && (touchUi || m.optBoolean("clipboard"))) View.VISIBLE else View.GONE
                btnPad -> if (touchUi && input) View.VISIBLE else View.GONE
                btnSaver -> if (settings != null) View.VISIBLE else View.GONE
                btnFiles -> if (m.optBoolean("files")) View.VISIBLE else View.GONE
                else -> if (i == toolbar.childCount - 1 || (touchUi && input)) View.VISIBLE else View.GONE
            }
        }
        setupFiles()
        updateModeButton()
        showPad(padWanted())
        applySaver()
        scheduleResize()
    }

    private fun showClosed(reason: String) {
        if (closed) return
        closed = true
        msg.visibility = View.VISIBLE
        msg.text = getString(R.string.closed, reason)
        Log.i(TAG, "closed: $reason")
        ui.postDelayed({ if (!isFinishing) finish() }, 2500)
    }

    private fun finishSession(why: String) {
        session?.let { it.end(); it.close() }
        session = null
        sessionNode = null
        decoder?.close(); decoder = null
        audio?.close(); audio = null
        if (why.isNotEmpty()) Log.i(TAG, why)
    }

    private fun leave() {
        finishSession("closed by the user")
        finish()
    }

    override fun onDestroy() {
        ui.removeCallbacks(resizeRun)
        hookRx?.let { unregisterReceiver(it) }
        sheet?.dismiss()
        finishSession("")
        fileExec.shutdown()
        File(cacheDir, FILES_DIR).deleteRecursively()
        netCb?.let { (getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager).unregisterNetworkCallback(it) }
        io.shutdown()
        probeThread?.quitSafely()
        super.onDestroy()
    }

    // ------------------------------------------------------------- geometry
    private fun onGuestSize(w: Int, h: Int) {
        if (w <= 0 || h <= 0 || (w == guestW && h == guestH)) return
        guestW = w; guestH = h
        apply(touch?.setGuest(w.toDouble(), h.toDouble()))
        layoutSurface()
    }

    /** Place the SurfaceView: fitted ("contain"), then zoomed and panned. */
    private fun layoutSurface() {
        val vw = screenBox.width.toDouble(); val vh = screenBox.height.toDouble()
        if (vw <= 0 || vh <= 0 || guestW <= 0) return
        val s = minOf(vw / guestW, vh / guestH)
        val v = touch?.view()
        val z = v?.zoom ?: 1.0
        val ox = (vw - guestW * s) / 2; val oy = (vh - guestH * s) / 2
        val lp = surfaceView.layoutParams as FrameLayout.LayoutParams
        val w = (guestW * s * z).roundToInt(); val h = (guestH * s * z).roundToInt()
        if (lp.width != w || lp.height != h) { lp.width = w; lp.height = h; surfaceView.layoutParams = lp }
        surfaceView.translationX = ((v?.tx ?: 0.0) + z * ox).toFloat()
        surfaceView.translationY = ((v?.ty ?: 0.0) + z * oy).toFloat()
        if (v != null && v.cursorVisible) {
            cursorView.visibility = View.VISIBLE
            cursorView.translationX = (v.cursorX - dp(7)).toFloat(); cursorView.translationY = (v.cursorY - dp(7)).toFloat()
        } else cursorView.visibility = View.GONE
        btnFit.visibility = if (z > 1.0 && settings != null && !tv) View.VISIBLE else View.GONE
    }

    private val resizeRun = Runnable {
        val h = hello ?: return@Runnable
        if (!h.optBoolean("resize") || !h.optBoolean("input", true) || kbd.open || closed) return@Runnable
        val current = session ?: return@Runnable
        val size = consoleViewport(screenBox.width, screenBox.height) ?: return@Runnable
        if (size == lastResize) return@Runnable
        lastResize = size
        Log.i(TAG, "resize ${size.first}x${size.second} sent")
        current.resize(size.first, size.second, 0)
    }

    private fun scheduleResize() {
        ui.removeCallbacks(resizeRun)
        ui.postDelayed(resizeRun, 400)
    }

    // ---------------------------------------------------------------- touch
    private val tickRun = Runnable { apply(touch?.tick(now())) }
    private fun now() = SystemClock.uptimeMillis().toDouble()

    /** Send the model's input and redraw zoom/pointer. */
    private fun apply(actions: List<TouchAction>?) {
        if (actions.isNullOrEmpty()) return
        var input = false
        var view = false
        for (a in actions) when (a) {
            is TouchAction.View -> view = true
            is TouchAction.Gesture -> { gestures++; if (BuildConfig.AUTOTEST_HOOKS) Log.i(TAG, "gesture ${a.name}") }
            is TouchAction.Button -> { input = true; if (a.down) markInput() }
            else -> input = true
        }
        if (input) session?.apply(actions)
        if (view) layoutSurface()
        ui.removeCallbacks(tickRun)
        touch?.nextDeadline()?.let { d -> ui.postAtTime(tickRun, d.toLong()) }
    }

    private fun onScreenTouch(e: MotionEvent): Boolean {
        if (pictureHidden()) return true
        if (e.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE) return onMouse(e)
        val t = touch ?: return true
        val i = e.actionIndex
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN ->
                apply(t.down(e.getPointerId(i).toLong(), e.getX(i).toDouble(), e.getY(i).toDouble(), now()))
            MotionEvent.ACTION_MOVE -> for (p in 0 until e.pointerCount)
                apply(t.moved(e.getPointerId(p).toLong(), e.getX(p).toDouble(), e.getY(p).toDouble(), now()))
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP ->
                apply(t.up(e.getPointerId(i).toLong(), e.getX(i).toDouble(), e.getY(i).toDouble(), now(), false))
            MotionEvent.ACTION_CANCEL -> for (p in 0 until e.pointerCount)
                apply(t.up(e.getPointerId(p).toLong(), e.getX(p).toDouble(), e.getY(p).toDouble(), now(), true))
        }
        return true
    }

    // --------------------------------------------------------- mouse (BT/USB)
    private var mouseButtons = 0
    private fun mouseAt(e: MotionEvent) {
        val g = touch?.guestOfView(e.x.toDouble(), e.y.toDouble()) ?: guestOf(e.x, e.y) ?: return
        session?.motionAbs(g[0], g[1])
    }

    /** Guest pixel without the touch model (node without touch settings). */
    private fun guestOf(x: Float, y: Float): List<Int>? {
        if (guestW <= 0) return null
        val s = minOf(screenBox.width.toDouble() / guestW, screenBox.height.toDouble() / guestH)
        val ox = (screenBox.width - guestW * s) / 2; val oy = (screenBox.height - guestH * s) / 2
        return listOf(((x - ox) / s).roundToInt().coerceIn(0, guestW - 1), ((y - oy) / s).roundToInt().coerceIn(0, guestH - 1))
    }

    private fun onMouse(e: MotionEvent): Boolean {
        mouseAt(e)
        val now = e.buttonState
        val map = listOf(MotionEvent.BUTTON_PRIMARY to 0, MotionEvent.BUTTON_TERTIARY to 1, MotionEvent.BUTTON_SECONDARY to 2, MotionEvent.BUTTON_BACK to 3, MotionEvent.BUTTON_FORWARD to 4)
        for ((bit, b) in map) {
            val was = mouseButtons and bit != 0; val isDown = now and bit != 0
            if (was != isDown) { if (isDown) markInput(); session?.button(b, isDown) }
        }
        mouseButtons = now
        if (relative() && now != 0 && !screenBox.hasPointerCapture()) screenBox.requestPointerCapture()
        return true
    }

    private fun onScreenGeneric(e: MotionEvent): Boolean {
        if (e.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) {
            when (e.actionMasked) {
                MotionEvent.ACTION_HOVER_MOVE -> { mouseAt(e); return true }
                MotionEvent.ACTION_SCROLL -> {
                    val dy = -e.getAxisValue(MotionEvent.AXIS_VSCROLL); val dx = e.getAxisValue(MotionEvent.AXIS_HSCROLL)
                    session?.wheel(dx.roundToInt(), dy.roundToInt()); return true
                }
                MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> return onMouse(e)
            }
        }
        return false
    }

    private fun onCapturedPointer(e: MotionEvent): Boolean {
        for (h in 0 until e.historySize) session?.motionRel(e.getHistoricalX(h).roundToInt(), e.getHistoricalY(h).roundToInt())
        session?.motionRel(e.x.roundToInt(), e.y.roundToInt())
        if (e.actionMasked == MotionEvent.ACTION_BUTTON_PRESS || e.actionMasked == MotionEvent.ACTION_BUTTON_RELEASE) onMouse(e)
        return true
    }

    private fun relative() = hello?.optString("profile") == "gaming" && hello?.optBoolean("relative") == true

    // ------------------------------------------------------------- keyboard
    // Input-to-picture latency, measured like the web client: after an
    // input, every decoded frame is compared (a small PixelCopy of the
    // SurfaceView) with the picture shown when the input left; the first
    // different picture ends the measurement. Debug and test builds only.
    private val measure = BuildConfig.AUTOTEST_HOOKS || BuildConfig.DEBUG
    private var probeThread: HandlerThread? = null
    private val probeHandler by lazy { Handler(HandlerThread("hx-probe").also { it.start(); probeThread = it }.looper) }
    @Volatile private var probeBase: IntArray? = null
    @Volatile private var probeBusy = false

    private fun probe(done: (IntArray?) -> Unit) {
        if (!surfaceView.holder.surface.isValid) { done(null); return }
        val bmp = Bitmap.createBitmap(PROBE_W, PROBE_H, Bitmap.Config.ARGB_8888)
        try {
            PixelCopy.request(surfaceView, bmp, { r ->
                if (r == PixelCopy.SUCCESS) {
                    val px = IntArray(PROBE_W * PROBE_H)
                    bmp.getPixels(px, 0, PROBE_W, 0, 0, PROBE_W, PROBE_H)
                    done(px)
                } else done(null)
                bmp.recycle()
            }, probeHandler)
        } catch (e: IllegalArgumentException) {
            bmp.recycle(); done(null)
        }
    }

    private fun markInput() {
        if (!measure) return
        if (keyAt != 0L) return // one measurement at a time: the first input of a burst
        val k = System.nanoTime()
        keyAt = k
        probeBase = null
        ui.post { probe { px -> if (keyAt == k) probeBase = px } }
    }

    private fun onFrame(@Suppress("UNUSED_PARAMETER") decodeUs: Long) {
        val k = keyAt
        if (k == 0L || probeBusy) return
        val elapsed = (System.nanoTime() - k) / 1e6
        if (elapsed > PROBE_GIVE_UP_MS) { keyAt = 0L; return }
        val base = probeBase ?: return
        probeBusy = true
        ui.post {
            probe { px ->
                probeBusy = false
                if (px == null || keyAt != k) return@probe
                var diff = 0
                for (i in px.indices) if (px[i] != base[i]) diff++
                if (diff > 0) {
                    keyAt = 0L
                    val ms = (System.nanoTime() - k) / 1e6
                    synchronized(latencies) { latencies.add(ms); if (latencies.size > 500) latencies.removeAt(0) }
                    if (BuildConfig.AUTOTEST_HOOKS) Log.i(TAG, "latency input->picture %.1f ms (%d probe pixels changed)".format(ms, diff))
                }
            }
        }
    }

    private fun sendKey(code: String, down: Boolean) {
        if (down) markInput()
        session?.key(code, down)
    }

    private fun releaseOnce() {
        for ((c, st) in modState.toMap()) if (st == "once") setMod(c, null)
    }

    private fun setMod(code: String, st: String?) {
        if (st == null) { if (modState.containsKey(code)) sendKey(code, false); modState.remove(code) }
        else { if (!modState.containsKey(code)) sendKey(code, true); modState[code] = st }
        modBtns[code]?.let { b ->
            val label = KeyMap.keyBar.first { it.second == code }.first
            b.text = if (st == "locked") "$label \u2022" else label
            b.alpha = if (st != null) 1f else 0.85f
            b.isSelected = st != null
        }
    }

    private fun tapKey(code: String) {
        sendKey(code, true); sendKey(code, false); typed++
        releaseOnce()
    }

    private fun keyBar(code: String) {
        when {
            code == "cad" -> { for (c in listOf("ControlLeft", "AltLeft", "Delete")) sendKey(c, true); for (c in listOf("Delete", "AltLeft", "ControlLeft")) sendKey(c, false) }
            code in KeyMap.modifiers -> setMod(code, when (modState[code]) { null -> "once"; "once" -> "locked"; else -> null })
            else -> tapKey(code)
        }
        if (kbd.open) kbd.requestFocus()
    }

    private fun typeText(t: String) {
        markInput()
        if (modState.isEmpty()) {
            session?.typeText(t); typed += t.length
        } else {
            // a latched modifier applies to the next character: send it as keys
            for (ch in t) { session?.typeText(ch.toString()); typed++; releaseOnce() }
        }
    }

    /** Key events the on-screen keyboard sends (Enter, Backspace, ...). */
    private fun softKey(e: KeyEvent): Boolean {
        val code = KeyMap.code(e.keyCode) ?: return false
        if (e.action == KeyEvent.ACTION_DOWN) { sendKey(code, true); typed++ } else if (e.action == KeyEvent.ACTION_UP) { sendKey(code, false); releaseOnce() }
        return true
    }

    private fun setKeyboard(on: Boolean) {
        if (on) kbd.show() else { kbd.hide(); for (c in modState.keys.toList()) setMod(c, null) }
        keybarScroll.visibility = if (on && settings?.keyBar == true) View.VISIBLE else View.GONE
        if (!on) scheduleResize()
    }

    override fun dispatchKeyEvent(e: KeyEvent): Boolean {
        if (pads.onKey(e)) return true
        if (tv && e.keyCode == KeyEvent.KEYCODE_MENU) {
            if (e.action == KeyEvent.ACTION_UP) {
                val show = toolbar.visibility != View.VISIBLE
                toolbar.visibility = if (show) View.VISIBLE else View.GONE
                if (show) toolbar.getChildAt(0)?.requestFocus() else toolbar.findFocus()?.clearFocus()
            }
            return true
        }
        if (toolbar.hasFocus() || keybarScroll.hasFocus()) return super.dispatchKeyEvent(e)
        val code = KeyMap.code(e.keyCode) ?: return super.dispatchKeyEvent(e)
        when (e.action) {
            KeyEvent.ACTION_DOWN -> { sendKey(code, true); typed++ }
            KeyEvent.ACTION_UP -> sendKey(code, false)
        }
        return true
    }

    override fun dispatchGenericMotionEvent(e: MotionEvent): Boolean {
        if (pads.onMotion(e)) return true
        return super.dispatchGenericMotionEvent(e)
    }

    private fun confirmLeave() {
        AlertDialog.Builder(this).setTitle(R.string.exit_title)
            .setPositiveButton(R.string.leave) { _, _ -> leave() }
            .setNegativeButton(R.string.stay, null).show()
    }

    private fun pasteToGuest() {
        if (hello?.optBoolean("input", true) != true || closed || pictureHidden()) return
        val c = (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).primaryClip ?: return
        val t = c.getItemAt(0)?.coerceToText(this)?.toString() ?: return
        if (hello?.optBoolean("clipboard") == true) session?.clipboard(t) else typeText(t)
    }

    // ----------------------------------------------------------- touch mode
    private fun toggleMode() {
        val t = touch ?: return
        val tp = !t.trackpad()
        apply(t.setTrackpad(tp))
        prefs.setChoice("touchMode", if (tp) "trackpad" else "touch")
        updateModeButton()
    }

    private fun updateModeButton() {
        btnMode.text = getString(if (touch?.trackpad() == true) R.string.mode_trackpad else R.string.mode_touch)
    }

    // -------------------------------------------------------------- gamepad
    private fun padSend(s: PadState) {
        markInput()
        session?.pad(s)
    }

    private fun virtualIndex(): Int {
        val used = pads.usedIndexes()
        return (0..3).firstOrNull { it !in used } ?: 3
    }

    private fun padWanted(): Boolean {
        val user = prefs.choice("vpad")
        if (user == "on" || user == "off") return user == "on" && !tv
        val s = settings ?: return false
        if (tv) return false
        return when (s.virtualGamepad) {
            "on" -> true
            "off" -> false
            else -> hello?.optString("profile") == "gaming" && hello?.optBoolean("gamepad") == true && !PadInput.anyConnected()
        }
    }

    private fun setChoiceAndShowPad(on: Boolean) {
        prefs.setChoice("vpad", if (on) "on" else "off")
        showPad(on)
    }

    private fun showPad(on: Boolean) {
        if (!on) vpad.releaseAll()
        vpad.visibility = if (on) View.VISIBLE else View.GONE
        btnPad.isSelected = on
    }

    // ----------------------------------------------------------- data saver
    private fun watchNetwork() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        metered = cm.isActiveNetworkMetered
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                val m = !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                if (m != metered) ui.post { metered = m; applySaver() }
            }
        }
        cm.registerDefaultNetworkCallback(cb)
        netCb = cb
    }

    /** (on, why) from the user's switch, the node's setting, or the network. */
    private fun saverOn(): Pair<Boolean, String> {
        val s = settings ?: return false to ""
        val user = prefs.choice("dataSaver")
        return when {
            user == "on" || user == "off" -> (user == "on") to getString(R.string.why_user)
            s.dataSaver == "on" -> true to getString(R.string.why_node)
            s.dataSaver == "off" -> false to getString(R.string.why_node)
            else -> metered to getString(if (metered) R.string.why_metered else R.string.why_unmetered)
        }
    }

    private fun applySaver() {
        val s = settings ?: return
        val (on, why) = saverOn()
        btnSaver.isSelected = on
        btnSaver.contentDescription = if (on) getString(R.string.saver_on, why, s.dataSaverMaxKbps, s.dataSaverMaxFps) else getString(R.string.saver_off, why)
        val key = if (on) "${s.dataSaverMaxKbps}/${s.dataSaverMaxFps}" else "0/0"
        // nothing to lift when it was never on
        if (key == limitsSent || (!on && limitsSent == null)) return
        val sess = session ?: return
        limitsSent = key
        if (on) sess.limits(s.dataSaverMaxKbps, s.dataSaverMaxFps) else sess.limits(0, 0)
        Log.i(TAG, "limits $key ($why)")
    }

    // ----------------------------------------------- files and the printer
    private fun filesRoot() = File(cacheDir, FILES_DIR)
    private fun fileUri(f: File): Uri = FileProvider.getUriForFile(this, "$packageName.files", f)

    /** Run [f] (starts another app's screen): the session survives the picture being lost meanwhile. */
    private fun external(f: () -> Unit) {
        externalUi = true
        try { f() } catch (e: Exception) { externalUi = false; throw e }
    }

    /** Tell the core where the guest's print jobs go (once per session, when both the node's hello and the session are there). */
    private fun setupFiles() {
        val s = session ?: return
        if (filesSetup || hello?.optBoolean("files") != true) return
        val d = File(filesRoot(), "print").apply { mkdirs() }
        s.filesPrintDir(d.absolutePath)
        filesSetup = true
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        // light/dark or a rotation: the sheet and the notice are built again with the new resources
        if (sheet?.showing == true) { sheet?.let { it.onDismiss {}; it.dismiss() }; sheet = null; openFiles() }
        printNotice.render()
    }

    private fun openFiles() {
        if (session == null) { Toast.makeText(this, R.string.files_not_connected, Toast.LENGTH_SHORT).show(); return }
        if (sheet?.showing == true) return
        val sh = FilesSheet(this, files, filesHost, getString(R.string.files_title, vm), prefs.filesSheetMaxDp)
        sh.onDismiss { if (sheet === sh) sheet = null }
        sheet = sh
        sh.show()
        requestList(files.path)
    }

    private fun requestList(path: String) {
        val s = session ?: run { Toast.makeText(this, R.string.files_not_connected, Toast.LENGTH_SHORT).show(); return }
        val req = files.beginList()
        s.filesList(req.toUInt(), path)
        sheet?.render()
    }

    private fun xfersChanged() {
        if (xferRender) return
        xferRender = true
        ui.postDelayed({ xferRender = false; sheet?.renderTransfers() }, 100)
    }

    private fun onFilesEvent(json: String) {
        val e = FilesEvent.parse(json) ?: return
        val change = files.apply(e)
        if (BuildConfig.AUTOTEST_HOOKS) when (e) {
            is FilesEvent.Listing -> Log.i(TAG, "files listing path=${e.path} entries=${e.entries.size} error=${e.error}")
            is FilesEvent.Done -> Log.i(TAG, "files done up=${e.up} name=${e.name} size=${e.size} path=${e.path}")
            is FilesEvent.Failed -> Log.i(TAG, "files failed name=${e.name} error=${e.error}")
            is FilesEvent.Print -> Log.i(TAG, "files print name=${e.name} size=${e.size} mime=${e.mime} path=${e.path}")
            is FilesEvent.Progress -> {}
        }
        when (e) {
            is FilesEvent.Done -> if (e.up) { dropUploadCopy(e.id); if (sheet?.showing == true) requestList(files.path) }
            is FilesEvent.Failed -> dropUploadCopy(e.id)
            else -> {}
        }
        when (change) {
            FilesState.Change.LISTING -> sheet?.render()
            FilesState.Change.TRANSFERS -> if (e is FilesEvent.Progress) xfersChanged() else sheet?.renderTransfers()
            FilesState.Change.PRINT -> printNotice.render()
            FilesState.Change.NONE -> {}
        }
    }

    private fun dropUploadCopy(id: Int) { upCopies.remove(id)?.let { d -> fileExec.execute { d.deleteRecursively() } } }

    private val filesHost = object : FilesHost {
        override fun listDir(path: String) = requestList(path)
        override fun download(path: String, name: String) {
            val s = session ?: return
            val id = files.newTransferId()
            files.startTransfer(id, false, name, 0)
            val dir = File(filesRoot(), "down/$id").apply { mkdirs() }
            s.filesDownload(id.toUInt(), path, dir.absolutePath)
            sheet?.renderTransfers()
        }
        override fun pickUpload() { external { pickUploads.launch(arrayOf("*/*")) } }
        override fun cancelTransfer(id: Int) {
            if (files.cancel(id)) session?.filesCancel(id.toUInt())
            dropUploadCopy(id)
            sheet?.renderTransfers()
        }
        override fun clearFinished() {
            for (t in files.clearFinished()) {
                dropUploadCopy(t.id)
                if (!t.up) File(filesRoot(), "down/${t.id}").let { d -> fileExec.execute { d.deleteRecursively() } }
            }
            sheet?.renderTransfers()
        }
        override fun save(t: Transfer) = startSave(File(t.path), t.name, false)
        override fun share(t: Transfer) = shareFile(File(t.path), t.name, mimeOf(t.name))
    }

    private val printHost = object : PrintHost {
        override fun openPrint(job: PrintJob) {
            val i = Intent(Intent.ACTION_VIEW).setDataAndType(fileUri(File(job.path)), job.mime).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            try { external { startActivity(i) } } catch (_: ActivityNotFoundException) {
                Toast.makeText(this@ConsoleActivity, R.string.print_no_viewer, Toast.LENGTH_LONG).show()
            }
        }
        override fun printPrint(job: PrintJob) {
            try {
                val pm = getSystemService(Context.PRINT_SERVICE) as PrintManager
                external { pm.print(job.name, PdfPrintAdapter(File(job.path), job.name), null) }
            } catch (e: Exception) {
                Toast.makeText(this@ConsoleActivity, getString(R.string.print_failed, e.message ?: ""), Toast.LENGTH_LONG).show()
            }
        }
        override fun savePrint(job: PrintJob) = startSave(File(job.path), job.name, job.mime == "application/pdf")
        override fun dismissPrint(job: PrintJob) {
            files.removePrint(job.id)
            File(job.path).let { f -> fileExec.execute { f.delete() } }
            printNotice.render()
        }
    }

    private fun mimeOf(name: String): String =
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: "application/octet-stream"

    private fun shareFile(f: File, name: String, mime: String) {
        val i = Intent(Intent.ACTION_SEND).setType(mime).putExtra(Intent.EXTRA_STREAM, fileUri(f)).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        external { startActivity(Intent.createChooser(i, getString(R.string.share_title, name))) }
    }

    private fun startSave(f: File, name: String, pdf: Boolean) {
        pendingSave = f; pendingSaveName = name
        external { if (pdf) savePdf.launch(name) else saveAny.launch(name) }
    }

    private fun finishSave(uri: Uri?) {
        val f = pendingSave; pendingSave = null
        if (uri == null || f == null) return
        fileExec.execute {
            val err = try {
                f.inputStream().use { i -> contentResolver.openOutputStream(uri, "w")!!.use { o -> i.copyTo(o) } }
                null
            } catch (e: Exception) { e.message ?: e.javaClass.simpleName }
            ui.post { Toast.makeText(this, if (err == null) getString(R.string.saved) else getString(R.string.save_failed, err), Toast.LENGTH_SHORT).show() }
        }
    }

    /** Files the user picked: copied into the cache (a content URI is not a path), then sent by the core. */
    private fun uploadUris(uris: List<Uri>) {
        if (session == null) return
        val dir = files.path
        for (uri in uris) {
            var name = uri.lastPathSegment ?: "file"
            var size = -1L
            try {
                contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                    if (c.moveToFirst()) {
                        c.getString(0)?.let { name = it }
                        if (!c.isNull(1)) size = c.getLong(1)
                    }
                }
            } catch (_: Exception) {}
            name = FilesState.safeName(name)
            val id = files.newTransferId()
            files.startTransfer(id, true, name, maxOf(size, 0L))
            fileExec.execute { copyAndSend(id, uri, name, size, dir) }
        }
        sheet?.renderTransfers()
    }

    private fun copyAndSend(id: Int, uri: Uri, name: String, size: Long, dir: String) {
        fun fail(why: String) { ui.post { files.failLocal(id, true, name, why); sheet?.renderTransfers() } }
        val max = prefs.filesMaxUploadBytes
        if (max > 0 && size > max) return fail(getString(R.string.xfer_too_big, FilesState.formatSize(max)))
        if (size > 0 && cacheDir.usableSpace - size < prefs.filesMinFreeBytes) return fail(getString(R.string.xfer_no_space, FilesState.formatSize(size)))
        val d = File(filesRoot(), "up/$id").apply { mkdirs() }
        val f = File(d, name)
        try {
            val input = contentResolver.openInputStream(uri) ?: throw java.io.IOException("no stream")
            input.use { i -> f.outputStream().use { o -> i.copyTo(o) } }
        } catch (e: Exception) {
            d.deleteRecursively()
            return fail(getString(R.string.xfer_unreadable))
        }
        ui.post {
            val t = files.transfers[id]
            val s = session
            if (t == null || t.finished || s == null) { d.deleteRecursively(); return@post }
            t.size = f.length()
            upCopies[id] = d
            s.filesUpload(id.toUInt(), f.absolutePath, dir)
            sheet?.renderTransfers()
        }
    }

    /** CI emulator e2e only (-PautotestHooks=true): the document picker cannot be driven, so a broadcast hands the same code a content URI. */
    private fun registerHooks() {
        val rx = object : BroadcastReceiver() {
            override fun onReceive(c: Context, i: Intent) {
                when (i.getStringExtra("cmd")) {
                    "seed-clipboard" -> {
                        val text = i.getStringExtra("text") ?: return
                        (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager)
                            .setPrimaryClip(ClipData.newPlainText("test", text))
                    }
                    "inspect-clipboard" -> {
                        val clip = (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).primaryClip
                        val text = clip?.getItemAt(0)?.text?.toString() ?: return
                        val digest = java.security.MessageDigest.getInstance("SHA-256").digest(text.toByteArray())
                        Log.i(TAG, "clipboard sha256=${digest.joinToString("") { "%02x".format(it) }}")
                    }
                    // the app's clipboard path of a session with the guest tools (policy "ask" on the node), without a guest agent
                    "clip-send" -> session?.clipboard(i.getStringExtra("text") ?: return)
                    "upload" -> {
                        val f = File(filesRoot(), "seed/" + (i.getStringExtra("name") ?: return))
                        if (f.isFile) { Log.i(TAG, "hook upload ${f.name} into '${files.path}'"); uploadUris(listOf(fileUri(f))) }
                    }
                }
            }
        }
        ContextCompat.registerReceiver(this, rx, IntentFilter("solutions.errant.horcrux.AUTOTEST"), ContextCompat.RECEIVER_EXPORTED)
        hookRx = rx
    }

    // ---------------------------------------------------------- diagnostics
    private val statsRun = object : Runnable {
        override fun run() {
            val d = decoder
            val l = synchronized(latencies) { latencies.sorted() }
            val med = if (l.isEmpty()) 0.0 else l[l.size / 2]
            Log.i(TAG, "stats frames=${d?.received?.get() ?: 0} decoded=${d?.decoded?.get() ?: 0} dropped=${d?.dropped?.get() ?: 0} restarts=${d?.restarts?.get() ?: 0} " +
                "size=${guestW}x$guestH codec=${d?.codecName ?: ""} typed=$typed gestures=$gestures vpad=${vpad.sent} " +
                "latency_n=${l.size} latency_median_ms=${"%.1f".format(med)} saver=$limitsSent vpadA=${vpad.centerOf(0)?.let { c -> val at = IntArray(2); vpad.getLocationOnScreen(at); "${c.first + at[0]},${c.second + at[1]}" } ?: ""} " +
                "view=${screenBox.width}x${screenBox.height} trackpad=${touch?.trackpad()} picture=${if (frameInfo.hidePicture) "hidden" else "shown"}")
            ui.postDelayed(this, 2000)
        }
    }

    override fun onResume() {
        super.onResume()
        externalUi = false
        if (BuildConfig.AUTOTEST_HOOKS || BuildConfig.DEBUG) ui.postDelayed(statsRun, 2000)
    }

    override fun onPause() {
        ui.removeCallbacks(statsRun)
        super.onPause()
    }

    companion object {
        private const val PROBE_W = 160
        private const val PROBE_H = 100
        private const val PROBE_GIVE_UP_MS = 2000.0

        private const val TAG = "HorcruxConsole"
        /** label bar height and frame width in dp */
        private const val BAR_DP = 32
        private const val BORDER_DP = 6
        private const val FILES_DIR = "hxfiles"
    }
}
