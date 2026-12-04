import HorcruxConsoleKit
import Security
import SwiftUI

@main
struct HorcruxConsoleApp: App {
    @StateObject private var model = AppModel()

    var body: some Scene {
        WindowGroup {
            RootView()
                .environmentObject(model)
                // horcrux-console://HOST[:PORT]/VM?profile=P&user=U (the web UI's "Open in the app", any page)
                .onOpenURL { model.open(url: $0) }
        }
    }
}

struct RootView: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        NavigationStack(path: $model.path) {
            ConnectView()
                .navigationDestination(for: Route.self) { r in
                    switch r {
                    case .vms: VmListView()
                    case let .console(vm): ConsoleScreen(vm: vm)
                    }
                }
        }
        // The fingerprint travels with the alert (`presenting:`): SwiftUI clears the presentation binding when a button
        // is tapped, possibly before the button's action runs, so the action must not read `pendingTrust` back.
        .alert("Trust this node?", isPresented: Binding(get: { model.pendingTrust != nil }, set: { if !$0 { model.pendingTrust = nil } }),
               presenting: model.pendingTrust) { fp in
            Button("Trust", role: .none) { model.trust(fp) }
                .accessibilityIdentifier("trust-confirm")
            Button("Cancel", role: .cancel) { model.pendingTrust = nil }
        } message: { fp in
            Text(AppModel.trustText(fp))
        }
    }
}

enum Route: Hashable {
    case vms
    case console(VmSummary)
}

/// Saved connection (no password: that is asked every time, or kept by iOS Passwords autofill).
struct SavedNode: Codable, Equatable {
    var node: String
    var user: String
}

/// Trusted node certificates, in this app's own Keychain items (never shared with other apps or synced). A decision
/// also holds in memory for the running app, so a Keychain that refuses the write (an unsigned build) cannot turn the
/// trust prompt into a loop; the failure is reported instead of being swallowed.
final class KeychainTrustStore: TrustStore {
    static let service = "solutions.errant.horcrux.console.trust"
    private var memory: [String: String] = [:]
    private(set) var lastError: OSStatus = errSecSuccess

    private func base(_ key: String) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: Self.service, kSecAttrAccount: key]
    }

    func fingerprint(for key: String) -> String? {
        if let m = memory[key] { return m }
        var q = base(key)
        q[kSecReturnData] = true
        q[kSecMatchLimit] = kSecMatchLimitOne
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
        return String(data: d, encoding: .utf8)
    }

    func setFingerprint(_ fp: String?, for key: String) {
        memory[key] = fp
        SecItemDelete(base(key) as CFDictionary)
        guard let fp else { return }
        var add = base(key)
        add[kSecValueData] = Data(fp.utf8)
        add[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        lastError = SecItemAdd(add as CFDictionary, nil)
    }
}

/// QA switches (launch arguments, used by the UI tests and the screenshot run; never set in normal use).
enum QA {
    static let defaults = UserDefaults.standard
    static var node: String? { defaults.string(forKey: "qaNode") }
    static var user: String? { defaults.string(forKey: "qaUser") }
    static var password: String? { defaults.string(forKey: "qaPassword") }
    /// "synthetic": the console uses the in-app synthetic node (no network) instead of the real transport.
    static var transport: String? { defaults.string(forKey: "qaTransport") }
    static var autoConnect: Bool { defaults.bool(forKey: "qaAutoConnect") }
    /// Fingerprint the QA run expects and accepts without the alert.
    static var trust: String? { defaults.string(forKey: "qaTrust") }
    /// Open this VM's console right after sign-in (screenshots).
    static var openVM: String? { defaults.string(forKey: "qaOpenVM") }
    /// Synthetic node: the guest prints a page once the session is up (the UI test of the print notice).
    static var printDemo: Bool { defaults.bool(forKey: "qaPrintDemo") }
    /// Files sheet: upload a small sample file on opening (the picker itself is system UI the tests do not drive), and
    /// do not pop the share sheet after a download (the test offers it through the row's Share button).
    static var filesUpload: Bool { defaults.bool(forKey: "qaFilesUpload") }
    static var noAutoShare: Bool { defaults.bool(forKey: "qaNoAutoShare") }
    /// Forget the trusted certificate of the QA node at start (the UI test that proves the trust prompt).
    static var forgetTrust: Bool { defaults.bool(forKey: "qaForgetTrust") }
}

@MainActor
final class AppModel: ObservableObject {
    @Published var path: [Route] = []
    @Published var node = ""
    @Published var user = ""
    @Published var password = ""
    @Published var busy = false
    @Published var error: String?
    @Published var vms: [VmSummary] = []
    @Published var pendingTrust: String?
    @Published var tfaChallenge: String?
    @Published var tfaCode = ""
    @Published var saved: [SavedNode] = []
    /// A console link waiting for sign-in.
    var pendingLink: ConsoleLink?
    /// QA runs only: the last sign-in steps with their time, read by the UI tests when a step does not finish.
    @Published var trace = ""
    private let traceStart = Date()

    func step(_ s: String) {
        guard QA.node != nil else { return }
        let line = String(format: "%.1fs %@", Date().timeIntervalSince(traceStart), s)
        trace = (trace.split(separator: "\n").suffix(15).map(String.init) + [line]).joined(separator: "\n")
    }

    let trust = KeychainTrustStore()
    private(set) var client: NodeClient?

    private let savedKey = "savedNodes"

    init() {
        if let d = UserDefaults.standard.data(forKey: savedKey), let s = try? JSONDecoder().decode([SavedNode].self, from: d) {
            saved = s
        }
        if let s = saved.first {
            node = s.node
            user = s.user
        }
        if let n = QA.node { node = n }
        if let u = QA.user { user = u }
        if let p = QA.password { password = p }
        if QA.forgetTrust, let b = try? NodeAPI.baseURL(node) { trust.setFingerprint(nil, for: NodeAPI.trustKey(b)) }
        if QA.autoConnect { Task { await connect() } }
    }

    static func trustText(_ fp: String) -> String {
        "The node presented a certificate this device has not seen before.\n\nSHA-256:\n\(fp)\n\nCompare it with the fingerprint on the node (Horcrux web UI: Administration > Certificates) before trusting it."
    }

    func open(url: URL) {
        guard let link = try? parseConsoleLink(url.absoluteString) else {
            error = "This link is not a Horcrux Console link."
            return
        }
        pendingLink = link
        node = link.node
        if let u = link.user { user = u }
        path = []
        password = ""
        if client?.token != nil, (try? NodeAPI.baseURL(link.node)) == client?.base { Task { await openPendingLink() } }
    }

    func connect() async {
        error = nil
        busy = true
        defer { busy = false }
        do {
            let c = try NodeClient(node: node, trust: trust)
            client = c
            step("login \(c.base.absoluteString) pinned=\(trust.fingerprint(for: NodeAPI.trustKey(c.base)) != nil)")
            switch try await c.login(user: user, password: password) {
            case .signedIn:
                step("login ok")
                password = ""
                await signedIn()
            case let .needsSecondFactor(ch, _):
                tfaChallenge = ch
            }
        } catch let NodeError.untrustedCertificate(fp) {
            step("untrusted \(fp.prefix(11))")
            if let want = QA.trust.flatMap(NodeAPI.normalizeFingerprint), want == fp {
                client?.trustPresented(fp)
                await connect()
            } else {
                pendingTrust = fp
            }
        } catch {
            step("login error \(error)")
            self.error = "\(error)"
        }
    }

    func submitSecondFactor() async {
        guard let c = client, let ch = tfaChallenge else { return }
        busy = true
        defer { busy = false }
        do {
            if case .signedIn = try await c.secondFactor(challenge: ch, code: tfaCode.trimmingCharacters(in: .whitespaces)) {
                tfaChallenge = nil
                tfaCode = ""
                password = ""
                await signedIn()
            }
        } catch {
            self.error = "\(error)"
        }
    }

    func trust(_ fp: String) {
        guard let c = client else { return }
        c.trustPresented(fp)
        pendingTrust = nil
        let saveError = trust.lastError
        Task {
            await connect()
            if saveError != errSecSuccess {
                error = "Trusted for this session, but iOS refused to save it (Keychain error \(saveError)): you will be asked again next time."
            }
        }
    }

    private func signedIn() async {
        let entry = SavedNode(node: node, user: user)
        saved.removeAll { $0 == entry }
        saved.insert(entry, at: 0)
        saved = Array(saved.prefix(10))
        if let d = try? JSONEncoder().encode(saved) { UserDefaults.standard.set(d, forKey: savedKey) }
        await refreshVms()
        path = [.vms]
        step("path vms")
        if let id = QA.openVM, pendingLink == nil, let n = try? NodeAPI.baseURL(node) {
            pendingLink = ConsoleLink(node: n.absoluteString, vm: id)
        }
        await openPendingLink()
    }

    private func openPendingLink() async {
        guard let link = pendingLink else { return }
        pendingLink = nil
        if let vm = vms.first(where: { $0.id == link.vm }) {
            path = [.vms, .console(vm)]
        } else {
            error = "VM \(link.vm) is not on this node or you may not see it."
        }
    }

    func refreshVms() async {
        guard let c = client else { return }
        step("vms")
        do {
            vms = try await c.vms().sorted { ($0.running ? 0 : 1, $0.name) < ($1.running ? 0 : 1, $1.name) }
            step("vms ok \(vms.count)")
        } catch {
            step("vms error \(error)")
            self.error = "\(error)"
        }
    }

    func signOut() {
        client = nil
        vms = []
        path = []
    }

    func target(for vm: VmSummary) -> ConsoleTarget? {
        guard let c = client, let t = c.token else { return nil }
        return ConsoleTarget(node: c.base, user: user, token: t, vm: vm.id,
                             pinnedSHA256: trust.fingerprint(for: NodeAPI.trustKey(c.base)))
    }
}
