#if canImport(Security) && canImport(CryptoKit)
import CryptoKit
import Foundation
import Security

/// Where trusted node certificates are kept (the app: its own Keychain items; tests: memory).
public protocol TrustStore: AnyObject {
    func fingerprint(for key: String) -> String?
    func setFingerprint(_ fp: String?, for key: String)
}

public final class MemoryTrustStore: TrustStore {
    private var m: [String: String] = [:]
    public init() {}
    public func fingerprint(for key: String) -> String? { m[key] }
    public func setFingerprint(_ fp: String?, for key: String) { m[key] = fp }
}

/// TLS trust for one node, like the desktop app: a certificate the system already trusts (a public CA, or a node CA
/// the user installed) is accepted; otherwise exactly the certificate whose SHA-256 the user confirmed is accepted
/// (trust on first use, with the fingerprint shown). A changed certificate is refused and reported.
final class PinningDelegate: NSObject, URLSessionDelegate, @unchecked Sendable {
    let pinned: String?
    private let lock = NSLock()
    private var _seen: String?
    private var _systemTrusted = false
    var seen: String? { lock.lock(); defer { lock.unlock() }; return _seen }
    var systemTrusted: Bool { lock.lock(); defer { lock.unlock() }; return _systemTrusted }

    init(pinned: String?) { self.pinned = pinned }

    static func leafFingerprint(_ trust: SecTrust) -> String? {
        guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate], let leaf = chain.first else { return nil }
        let der = SecCertificateCopyData(leaf) as Data
        return NodeAPI.formatFingerprint(Array(SHA256.hash(data: der)))
    }

    func urlSession(_: URLSession, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void)
    {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let trust = challenge.protectionSpace.serverTrust
        else {
            completionHandler(.performDefaultHandling, nil)
            return
        }
        let fp = Self.leafFingerprint(trust)
        let sys = SecTrustEvaluateWithError(trust, nil)
        lock.lock()
        _seen = fp
        _systemTrusted = sys
        lock.unlock()
        if let pinned, let fp, pinned == fp {
            completionHandler(.useCredential, URLCredential(trust: trust))
        } else if pinned == nil, sys {
            completionHandler(.performDefaultHandling, nil)
        } else {
            completionHandler(.cancelAuthenticationChallenge, nil)
        }
    }
}

/// The node API over HTTPS (login with optional second factor, VM list, console status).
public final class NodeClient {
    public let base: URL
    public private(set) var token: String?
    let trust: TrustStore
    private let delegate: PinningDelegate
    private let session: URLSession

    public init(node: String, trust: TrustStore) throws {
        base = try NodeAPI.baseURL(node)
        self.trust = trust
        delegate = PinningDelegate(pinned: trust.fingerprint(for: NodeAPI.trustKey(base)))
        let cfg = URLSessionConfiguration.ephemeral
        cfg.waitsForConnectivity = false
        cfg.timeoutIntervalForRequest = 20
        session = URLSession(configuration: cfg, delegate: delegate, delegateQueue: nil)
    }

    deinit { session.invalidateAndCancel() }

    /// The fingerprint of the certificate the node presented on the last connection.
    public var presentedFingerprint: String? { delegate.seen }

    /// Store the presented certificate as trusted for this node (after the user confirmed its fingerprint). A new
    /// `NodeClient` must be made afterwards (the session keeps the old trust decision).
    public func trustPresented(_ fp: String) {
        trust.setFingerprint(fp, for: NodeAPI.trustKey(base))
    }

    func send(_ r: URLRequest) async throws -> (Int, Data) {
        do {
            let (data, resp) = try await session.data(for: r)
            return ((resp as? HTTPURLResponse)?.statusCode ?? 0, data)
        } catch let e as URLError where [.cancelled, .serverCertificateUntrusted, .serverCertificateHasUnknownRoot,
                                         .serverCertificateNotYetValid, .serverCertificateHasBadDate,
                                         .secureConnectionFailed].contains(e.code)
        {
            if let seen = delegate.seen {
                if let pinned = delegate.pinned, pinned != seen {
                    throw NodeError.certificateChanged(trusted: pinned, presented: seen)
                }
                if !delegate.systemTrusted { throw NodeError.untrustedCertificate(sha256: seen) }
            }
            throw NodeError.network(e.localizedDescription)
        } catch let e as NodeError {
            throw e
        } catch {
            throw NodeError.network(error.localizedDescription)
        }
    }

    public func login(user: String, password: String) async throws -> LoginResult {
        let (st, d) = try await send(NodeAPI.loginRequest(base, user: user, password: password))
        let r = try NodeAPI.parseLogin(status: st, data: d)
        if case let .signedIn(t, _) = r { token = t }
        return r
    }

    public func secondFactor(challenge: String, code: String) async throws -> LoginResult {
        let (st, d) = try await send(NodeAPI.tfaRequest(base, challenge: challenge, code: code))
        let r = try NodeAPI.parseLogin(status: st, data: d)
        if case let .signedIn(t, _) = r { token = t }
        return r
    }

    public func vms() async throws -> [VmSummary] {
        let (st, d) = try await send(NodeAPI.request(base, "GET", "/vms", token: token))
        return try NodeAPI.parseVms(status: st, data: d)
    }

    public func consoleStatus(vm: String) async throws -> ConsoleStatus {
        let id = vm.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? vm
        let (st, d) = try await send(NodeAPI.request(base, "GET", "/console/\(id)/hxc/status", token: token))
        return try NodeAPI.parseConsoleStatus(status: st, data: d)
    }

    /// The browser console page of a VM (the mobile web client), for "Open in Safari".
    public func webConsoleURL(vm: String) -> URL {
        let id = vm.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? vm
        return URL(string: base.absoluteString + "/api/console/\(id)/hxc")!
    }
}
#endif
