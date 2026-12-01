import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// A VM row from `GET /api/vms` (fields the app shows; the rest is ignored).
public struct VmSummary: Decodable, Hashable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var status: String
    public var cpus: Int?
    public var memory: Int?

    public var running: Bool { status.lowercased() == "running" }
}

/// `GET /api/console/{vm}/hxc/status`.
public struct ConsoleStatus: Decodable, Equatable, Sendable {
    public var available: Bool
    public var reason: String?
}

/// Result of `POST /api/auth/login` (or `/api/auth/tfa`).
public enum LoginResult: Equatable, Sendable {
    /// Signed in: the API ticket (sent as a bearer token).
    case signedIn(ticket: String, username: String)
    /// Password right, second factor needed: finish with `tfaRequest`.
    case needsSecondFactor(challenge: String, methods: [String])
}

public enum NodeError: Error, Equatable, CustomStringConvertible {
    case badURL(String)
    /// TLS: the node presented a certificate the app does not trust yet. `sha256` = colon-separated hex of the leaf.
    case untrustedCertificate(sha256: String)
    /// TLS: the node's certificate changed from the one the user trusted.
    case certificateChanged(trusted: String, presented: String)
    case refused(status: Int, message: String)
    case badAnswer(String)
    case network(String)

    public var description: String {
        switch self {
        case let .badURL(s): return "node address: \(s)"
        case let .untrustedCertificate(fp): return "the node's certificate is not trusted yet (SHA-256 \(fp))"
        case let .certificateChanged(t, p):
            return "the node's certificate changed: trusted \(t), presented \(p). Check it on the node before trusting the new one."
        case let .refused(st, m): return st == 401 || st == 403 ? "sign-in refused: \(m)" : "the node answered \(st): \(m)"
        case let .badAnswer(s): return "unexpected answer from the node: \(s)"
        case let .network(s): return s
        }
    }
}

/// Requests and answers of the node API used by the app. Networking lives in `NodeClient` (Apple platforms), this part
/// is plain data so it is tested anywhere.
public enum NodeAPI {
    /// Normalise what the user typed: `node`, `node:8006`, `https://node:8006/` -> `https://node:8006`. A bare host
    /// gets the node's API port (8006). Plain http is refused: the app only talks TLS to a node.
    public static func baseURL(_ typed: String, defaultPort: Int = 8006) throws -> URL {
        var s = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        while s.hasSuffix("/") { s.removeLast() }
        if s.isEmpty { throw NodeError.badURL("empty") }
        if s.lowercased().hasPrefix("http://") { throw NodeError.badURL("plain http is not supported, use https") }
        if !s.lowercased().hasPrefix("https://") { s = "https://" + s }
        guard var c = URLComponents(string: s), let host = c.host, !host.isEmpty, c.user == nil, c.password == nil,
              c.path.isEmpty || c.path == "/", c.query == nil, c.fragment == nil
        else { throw NodeError.badURL(typed) }
        if c.port == nil { c.port = defaultPort }
        c.path = ""
        guard let u = c.url else { throw NodeError.badURL(typed) }
        return u
    }

    /// `host:port` key the trusted fingerprint is stored under.
    public static func trustKey(_ base: URL) -> String {
        "\(base.host ?? ""):\(base.port ?? 443)"
    }

    public static func request(_ base: URL, _ method: String, _ path: String, token: String? = nil,
                               body: [String: Any]? = nil) -> URLRequest
    {
        var r = URLRequest(url: URL(string: base.absoluteString + "/api" + path)!)
        r.httpMethod = method
        r.timeoutInterval = 20
        r.setValue("application/json", forHTTPHeaderField: "Accept")
        if let token { r.setValue("Bearer " + token, forHTTPHeaderField: "Authorization") }
        if let body {
            r.setValue("application/json", forHTTPHeaderField: "Content-Type")
            r.httpBody = try? JSONSerialization.data(withJSONObject: body, options: [.sortedKeys])
        }
        return r
    }

    public static func loginRequest(_ base: URL, user: String, password: String) -> URLRequest {
        request(base, "POST", "/auth/login", body: ["username": user, "password": password])
    }

    public static func tfaRequest(_ base: URL, challenge: String, code: String) -> URLRequest {
        request(base, "POST", "/auth/tfa", body: ["ticket": challenge, "code": code])
    }

    static func message(_ data: Data) -> String {
        if let o = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] {
            for k in ["message", "error", "detail"] { if let m = o[k] as? String { return m } }
        }
        return String(decoding: data.prefix(300), as: UTF8.self)
    }

    public static func check(status: Int, data: Data) throws {
        guard (200 ..< 300).contains(status) else { throw NodeError.refused(status: status, message: message(data)) }
    }

    public static func parseLogin(status: Int, data: Data) throws -> LoginResult {
        try check(status: status, data: data)
        guard let o = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
            throw NodeError.badAnswer("login answer is not JSON")
        }
        if o["tfa_required"] as? Bool == true, let t = o["ticket"] as? String {
            return .needsSecondFactor(challenge: t, methods: o["methods"] as? [String] ?? [])
        }
        guard let t = (o["ticket"] as? String) ?? (o["token"] as? String), !t.isEmpty else {
            throw NodeError.badAnswer("login answer has no ticket")
        }
        return .signedIn(ticket: t, username: o["username"] as? String ?? "")
    }

    public static func parseVms(status: Int, data: Data) throws -> [VmSummary] {
        try check(status: status, data: data)
        do {
            return try JSONDecoder().decode([VmSummary].self, from: data)
        } catch {
            throw NodeError.badAnswer("VM list: \(error)")
        }
    }

    public static func parseConsoleStatus(status: Int, data: Data) throws -> ConsoleStatus {
        try check(status: status, data: data)
        do {
            return try JSONDecoder().decode(ConsoleStatus.self, from: data)
        } catch {
            throw NodeError.badAnswer("console status: \(error)")
        }
    }

    /// SHA-256 fingerprint as the node shows it (Administration > Certificates): upper-case hex pairs joined by colons.
    public static func formatFingerprint(_ digest: [UInt8]) -> String {
        digest.map { String(format: "%02X", $0) }.joined(separator: ":")
    }

    /// Accepts `AB:CD...`, `abcd...` or with spaces; returns the canonical form or nil.
    public static func normalizeFingerprint(_ s: String) -> String? {
        let hex = s.uppercased().filter { $0.isHexDigit }
        let stripped = s.filter { !$0.isHexDigit && $0 != ":" && $0 != " " }
        guard hex.count == 64, stripped.isEmpty else { return nil }
        var out = [String]()
        var i = hex.startIndex
        while i < hex.endIndex {
            let j = hex.index(i, offsetBy: 2)
            out.append(String(hex[i ..< j]))
            i = j
        }
        return out.joined(separator: ":")
    }
}
