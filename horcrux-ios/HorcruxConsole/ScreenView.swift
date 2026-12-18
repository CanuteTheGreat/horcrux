import AVFoundation
import GameController
import HorcruxConsoleKit
import SwiftUI
import UIKit

/// The remote screen: shows the decoded picture, takes touches (the shared touch model), the iPad pointer (mouse and
/// trackpad: hover, buttons, scroll), the soft keyboard (UIKeyInput) and hardware keyboards (UIPress HID usages).
final class ScreenView: UIView, UIKeyInput {
    weak var controller: ConsoleController?
    private var holdWork: DispatchWorkItem?
    private var ids: [ObjectIdentifier: Int] = [:]
    private var nextId = 1
    private var pointerButtons: UIEvent.ButtonMask = []
    private var wheelAccum = CGPoint.zero
    private lazy var keyBar = KeyBarView()
    var softKeyboard = false {
        didSet {
            guard softKeyboard != oldValue else { return }
            reloadInputViews()
            if !isFirstResponder { becomeFirstResponder() }
        }
    }

    var session: ConsoleSession? { controller?.session }

    override init(frame: CGRect) {
        super.init(frame: frame)
        isMultipleTouchEnabled = true
        backgroundColor = .black
        accessibilityIdentifier = "console-screen"
        isAccessibilityElement = true
        accessibilityLabel = "Remote screen"
        accessibilityTraits = .allowsDirectInteraction
        let hover = UIHoverGestureRecognizer(target: self, action: #selector(hovered(_:)))
        addGestureRecognizer(hover)
        let scroll = UIPanGestureRecognizer(target: self, action: #selector(scrolled(_:)))
        scroll.allowedScrollTypesMask = .all
        scroll.allowedTouchTypes = [] // scroll-wheel/trackpad scroll only; fingers go to touchesBegan
        addGestureRecognizer(scroll)
    }

    @available(*, unavailable) required init?(coder _: NSCoder) { fatalError() }

    func attach(_ c: ConsoleController) {
        controller = c
        c.screen = self
        layer.addSublayer(c.displayLayer)
        keyBar.keyboard = c.session.keyboard
        c.session.keyboard.onModifiersChanged = { [weak self] in self?.keyBar.refresh() }
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard let c = controller else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        c.displayLayer.anchorPoint = .zero
        c.displayLayer.bounds = bounds
        c.displayLayer.position = .zero
        CATransaction.commit()
        c.session.touch.viewSize = Pt(Double(bounds.width), Double(bounds.height))
        c.session.touch.screenScale = Double(window?.screen.scale ?? 2)
        applyZoom()
        reportSize()
    }

    func reportSize() {
        let scale = window?.screen.scale ?? 1
        controller?.viewportChanged(width: Double(bounds.width * scale), height: Double(bounds.height * scale))
    }

    /// Zoom and pan: content point p shows at t + zoom * p (anchor top-left), the touch model's geometry.
    func applyZoom() {
        guard let c = controller else { return }
        let t = c.session.touch
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        c.displayLayer.transform = CATransform3DConcat(CATransform3DMakeScale(t.zoom, t.zoom, 1),
                                                       CATransform3DMakeTranslation(t.tx, t.ty, 0))
        CATransaction.commit()
        setNeedsDisplay()
        cursorLayer.isHidden = !(t.mode == .trackpad && t.cursor != nil && session?.hello?.relativePointer != true)
        if let cur = t.cursor, let p = t.viewPoint(gx: cur.x, gy: cur.y) {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            cursorLayer.position = CGPoint(x: p.x, y: p.y)
            CATransaction.commit()
        }
    }

    /// Trackpad mode: the stream carries no pointer, the client draws one.
    private lazy var cursorLayer: CAShapeLayer = {
        let l = CAShapeLayer()
        let path = UIBezierPath()
        path.move(to: .zero)
        path.addLine(to: CGPoint(x: 0, y: 18))
        path.addLine(to: CGPoint(x: 5, y: 13))
        path.addLine(to: CGPoint(x: 12, y: 13))
        path.close()
        l.path = path.cgPath
        l.fillColor = UIColor.white.cgColor
        l.strokeColor = UIColor.black.cgColor
        l.lineWidth = 1
        l.anchorPoint = .zero
        l.bounds = CGRect(x: 0, y: 0, width: 12, height: 18)
        l.isHidden = true
        layer.addSublayer(l)
        return l
    }()

    func helloArrived() {
        layer.addSublayer(cursorLayer)
        applyZoom()
        if session?.hello?.viewOnly == false { becomeFirstResponder() }
        reportSize()
    }

    // MARK: touches

    private func id(_ t: UITouch, create: Bool) -> Int? {
        let k = ObjectIdentifier(t)
        if let i = ids[k] { return i }
        guard create else { return nil }
        nextId += 1
        ids[k] = nextId
        return nextId
    }

    private func pt(_ t: UITouch) -> Pt {
        let p = t.location(in: self)
        return Pt(Double(p.x), Double(p.y))
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let s = session else { return }
        for t in touches {
            if t.type == .indirectPointer {
                pointerPress(t, event: event)
                continue
            }
            if let deadline = s.touch.touchBegan(id: id(t, create: true)!, at: pt(t), time: nowMs()) {
                holdWork?.cancel()
                let w = DispatchWorkItem { [weak self] in self?.session?.touch.holdTimer(time: nowMs()) }
                holdWork = w
                DispatchQueue.main.asyncAfter(deadline: .now() + max(0, deadline - nowMs()) / 1000, execute: w)
            }
            controller?.taps += 1
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with _: UIEvent?) {
        guard let s = session else { return }
        var moves: [(id: Int, at: Pt)] = []
        for t in touches {
            if t.type == .indirectPointer {
                if let p = s.touch.guestPoint(pt(t)) { s.input.move(x: p.x, y: p.y) }
                continue
            }
            if let i = id(t, create: false) { moves.append((i, pt(t))) }
        }
        if !moves.isEmpty { s.touch.touchesMoved(moves, time: nowMs()) }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) { ended(touches, event, cancelled: false) }
    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { ended(touches, event, cancelled: true) }

    private func ended(_ touches: Set<UITouch>, _ event: UIEvent?, cancelled: Bool) {
        guard let s = session else { return }
        for t in touches {
            if t.type == .indirectPointer {
                pointerRelease(event)
                continue
            }
            if let i = id(t, create: false) {
                s.touch.touchEnded(id: i, at: pt(t), time: nowMs(), cancelled: cancelled)
                ids[ObjectIdentifier(t)] = nil
            }
        }
    }

    // MARK: iPad pointer (mouse, trackpad)

    private func pointerPress(_ t: UITouch, event: UIEvent?) {
        guard let s = session, s.touch.active else { return }
        if let p = s.touch.guestPoint(pt(t)) { s.input.mark(); s.input.move(x: p.x, y: p.y) }
        let mask = event?.buttonMask ?? .primary
        let b: MouseButton = mask.contains(.secondary) ? .right : mask.contains(UIEvent.ButtonMask.button(3)) ? .middle : .left
        pointerButtons = mask
        s.input.button(b, down: true)
        lastPointerButton = b
    }

    private var lastPointerButton: MouseButton = .left

    private func pointerRelease(_: UIEvent?) {
        session?.input.button(lastPointerButton, down: false)
        pointerButtons = []
    }

    @objc private func hovered(_ g: UIHoverGestureRecognizer) {
        guard let s = session, s.touch.active, g.state == .began || g.state == .changed else { return }
        let l = g.location(in: self)
        if let p = s.touch.guestPoint(Pt(Double(l.x), Double(l.y))) { s.input.move(x: p.x, y: p.y) }
    }

    @objc private func scrolled(_ g: UIPanGestureRecognizer) {
        guard let s = session, s.touch.active else { return }
        let d = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        wheelAccum.x += d.x
        wheelAccum.y += d.y
        let step = CGFloat(s.settings?.scrollStepPx ?? 40)
        while abs(wheelAccum.y) >= step {
            let sg: CGFloat = wheelAccum.y > 0 ? 1 : -1
            s.input.wheel(dx: 0, dy: -Int(sg))
            wheelAccum.y -= sg * step
        }
        while abs(wheelAccum.x) >= step {
            let sg: CGFloat = wheelAccum.x > 0 ? 1 : -1
            s.input.wheel(dx: -Int(sg), dy: 0)
            wheelAccum.x -= sg * step
        }
    }

    // MARK: keyboard

    override var canBecomeFirstResponder: Bool { true }
    /// No soft keyboard unless asked for: an empty input view keeps this the first responder (hardware keys arrive)
    /// without covering the screen.
    override var inputView: UIView? { softKeyboard ? nil : UIView(frame: .zero) }
    override var inputAccessoryView: UIView? { softKeyboard && (controller?.keyBarWanted ?? false) ? keyBar : nil }
    var hasText: Bool { true }
    var keyboardType: UIKeyboardType = .asciiCapable
    var autocorrectionType: UITextAutocorrectionType = .no
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var spellCheckingType: UITextSpellCheckingType = .no
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var returnKeyType: UIReturnKeyType = .default

    func insertText(_ text: String) { session?.keyboard.type(text) }
    func deleteBackward() { session?.keyboard.backspace() }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var rest = Set<UIPress>()
        for p in presses {
            if let k = p.key, session?.touch.active == true, session?.keyboard.hardwareKey(hidUsage: k.keyCode.rawValue, down: true) == true {
                continue
            }
            rest.insert(p)
        }
        if !rest.isEmpty { super.pressesBegan(rest, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var rest = Set<UIPress>()
        for p in presses {
            if let k = p.key, session?.touch.active == true, session?.keyboard.hardwareKey(hidUsage: k.keyCode.rawValue, down: false) == true {
                continue
            }
            rest.insert(p)
        }
        if !rest.isEmpty { super.pressesEnded(rest, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        pressesEnded(presses, with: event)
    }
}

/// Esc, Tab, sticky Ctrl/Alt/Shift/Win, arrows, F-keys, Ctrl+Alt+Del above the soft keyboard (the web client's key bar).
final class KeyBarView: UIInputView {
    weak var keyboard: SoftKeyboard?
    private let stack = UIStackView()
    private var buttons: [String: UIButton] = [:]

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 320, height: 44), inputViewStyle: .keyboard)
        autoresizingMask = .flexibleWidth
        let scroll = UIScrollView()
        scroll.showsHorizontalScrollIndicator = false
        scroll.translatesAutoresizingMaskIntoConstraints = false
        addSubview(scroll)
        stack.axis = .horizontal
        stack.spacing = 6
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)
        NSLayoutConstraint.activate([
            scroll.leadingAnchor.constraint(equalTo: leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: trailingAnchor),
            scroll.topAnchor.constraint(equalTo: topAnchor),
            scroll.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor, constant: 6),
            stack.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor, constant: -6),
            stack.centerYAnchor.constraint(equalTo: scroll.centerYAnchor),
            stack.heightAnchor.constraint(equalToConstant: 34),
        ])
        for (label, code) in KeyMap.keyBar {
            var cfg = UIButton.Configuration.gray()
            cfg.title = label
            cfg.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
            let b = UIButton(configuration: cfg, primaryAction: UIAction { [weak self] _ in self?.keyboard?.keyBarTap(code) })
            b.accessibilityIdentifier = "kb-\(code)"
            buttons[code] = b
            stack.addArrangedSubview(b)
        }
    }

    @available(*, unavailable) required init?(coder _: NSCoder) { fatalError() }

    func refresh() {
        for (code, name) in KeyMap.modifiers {
            guard let b = buttons[code] else { continue }
            let st = keyboard?.mods[code]
            var cfg = st == nil ? UIButton.Configuration.gray() : UIButton.Configuration.filled()
            cfg.title = name + (st == .locked ? " \u{2022}" : "")
            cfg.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
            b.configuration = cfg
        }
    }
}

/// UIKit host of the screen (pointer lock for the gaming profile lives on a view controller).
final class ScreenViewController: UIViewController {
    let screen = ScreenView(frame: .zero)
    var lockPointer = false { didSet { setNeedsUpdateOfPrefersPointerLocked() } }
    override var prefersPointerLocked: Bool { lockPointer }
    override func loadView() { view = screen }

    // A drag on the screen is guest input (trackpad motion, a swipe in the guest), never "go back": since iOS 26 a
    // swipe from anywhere in the content pops the navigation stack, and a trackpad drag to the right left the
    // console (found by the UI test's trackpad drag). Back stays on the toolbar's back button and the screen edge
    // swipe is off too while the console is shown; both are restored when it goes away.
    private var popWasEnabled: (edge: Bool, content: Bool)?

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard let nav = navigationController, popWasEnabled == nil else { return }
        var content = false
        if #available(iOS 26.0, *), let g = nav.interactiveContentPopGestureRecognizer {
            content = g.isEnabled
            g.isEnabled = false
        }
        popWasEnabled = (nav.interactivePopGestureRecognizer?.isEnabled ?? false, content)
        nav.interactivePopGestureRecognizer?.isEnabled = false
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        guard let nav = navigationController, let was = popWasEnabled else { return }
        nav.interactivePopGestureRecognizer?.isEnabled = was.edge
        if #available(iOS 26.0, *) { nav.interactiveContentPopGestureRecognizer?.isEnabled = was.content }
        popWasEnabled = nil
    }
}

struct ScreenRepresentable: UIViewControllerRepresentable {
    let controller: ConsoleController

    func makeUIViewController(context _: Context) -> ScreenViewController {
        let vc = ScreenViewController()
        vc.screen.attach(controller)
        return vc
    }

    func updateUIViewController(_ vc: ScreenViewController, context _: Context) {
        vc.screen.softKeyboard = controller.keyboardOn
        vc.lockPointer = controller.session.hello?.relativePointer == true
    }
}

/// The console page: the screen, a slim toolbar, and the on-screen gamepad.
struct ConsoleScreen: View {
    let vm: VmSummary
    let viewOnly: Bool
    @EnvironmentObject var model: AppModel
    @StateObject private var c: ConsoleHolder = .init()
    @Environment(\.openURL) private var openURL

    var body: some View {
        Group {
            if let ctl = c.controller, ctl.available {
                ConsoleBody(c: ctl, target: model.target(for: vm, viewOnly: viewOnly), vmName: vm.name)
            } else {
                unavailable
            }
        }
        .navigationTitle(vm.name)
        .navigationBarTitleDisplayMode(.inline)
        .onAppear { c.start(model.target(for: vm, viewOnly: viewOnly)) }
        .onDisappear { c.stop() }
    }

    private var unavailable: some View {
        VStack(spacing: 16) {
            Image(systemName: "display").font(.system(size: 48)).foregroundStyle(.secondary)
            Text("The native console arrives with the Horcrux client core, which is still being built.")
                .multilineTextAlignment(.center)
            Text("Until then, open this VM's console in Safari: it has the same touch controls, key bar, zoom and gamepad.")
                .font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
            if let u = model.client?.webConsoleURL(vm: vm.id) {
                Button("Open in Safari") { openURL(u) }.buttonStyle(.borderedProminent)
                    .accessibilityIdentifier("open-safari")
            }
        }
        .padding(32)
        .accessibilityIdentifier("console-unavailable")
    }
}

@MainActor
final class ConsoleHolder: ObservableObject {
    @Published var controller: ConsoleController?
    func start(_ target: ConsoleTarget?) {
        guard controller == nil else { return }
        let t = target ?? (QA.transport == "synthetic"
            ? ConsoleTarget(node: URL(string: "https://synthetic.invalid")!, token: "qa", vm: "qa") : nil)
        controller = ConsoleController(target: t)
    }

    func stop() {
        controller?.stop()
        controller = nil
    }
}

struct ConsoleBody: View {
    @ObservedObject var c: ConsoleController
    let target: ConsoleTarget?
    let vmName: String
    @State private var showFiles = false
    @State private var showSessions = false

    var body: some View {
        ZStack(alignment: .top) {
            Color.black.ignoresSafeArea()
            ScreenRepresentable(controller: c)
                .ignoresSafeArea(.container, edges: [.bottom, .horizontal])
            if c.padVisible { VirtualGamepad(input: c.session.input).ignoresSafeArea() }
            // machine-readable state for the UI tests (invisible)
            StatsText(box: c.stats)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
        }
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button { c.keyboardOn.toggle() } label: { Image(systemName: c.keyboardOn ? "keyboard.chevron.compact.down" : "keyboard") }
                    .accessibilityIdentifier("btn-kbd").accessibilityLabel("Keyboard")
                    .disabled(c.viewOnly)
                Button { c.toggleMode() } label: {
                    Image(systemName: c.session.touch.mode == .trackpad ? "rectangle.and.hand.point.up.left" : "hand.point.up.left")
                }
                .accessibilityIdentifier("btn-mode").accessibilityLabel(c.session.touch.mode == .trackpad ? "Trackpad mode" : "Touch mode")
                Menu {
                    if !c.viewOnly {
                        Button("Ctrl+Alt+Del") { c.session.input.ctrlAltDel() }
                        Button(c.padVisible ? "Hide gamepad" : "Show gamepad") { c.padOn = !c.padVisible }
                    }
                    if c.clipboardAvailable && !c.viewOnly {
                        Button("Send clipboard") { c.sendClipboard() }
                            .accessibilityIdentifier("send-clipboard")
                    }
                    #if canImport(HorcruxClientCore)
                    if target != nil {
                        Button("Sessions") { c.keyboardOn = false; showSessions = true }
                            .accessibilityIdentifier("btn-sessions")
                    }
                    if c.filesAvailable {
                        Button("Files") { c.keyboardOn = false; showFiles = true }
                            .accessibilityIdentifier("btn-files")
                    }
                    #endif
                    Button(c.session.saver.on ? "Data saver: on (\(c.session.saver.why))" : "Data saver: off (\(c.session.saver.why))") { c.toggleSaver() }
                        .accessibilityIdentifier("btn-saver")
                    if c.zoomed { Button("Fit to screen") { c.session.touch.fitToScreen() } }
                } label: { Image(systemName: "ellipsis.circle") }
                    .accessibilityIdentifier("btn-more")
            }
        }
        #if canImport(HorcruxClientCore)
        .sheet(isPresented: $showFiles) { FilesView(files: c.files) }
        .sheet(isPresented: $showSessions) {
            if let target { SessionsView(target: target, title: vmName) }
        }
        #endif
        .onChange(of: c.keyboardOn) { _, on in if !on { c.screen?.reportSize() } }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Text(c.statusText).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                .padding(.horizontal, 8).padding(.vertical, 2)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.black.opacity(0.6))
                .accessibilityIdentifier("console-status")
        }
        .persistentSystemOverlays(.hidden)
    }
}
