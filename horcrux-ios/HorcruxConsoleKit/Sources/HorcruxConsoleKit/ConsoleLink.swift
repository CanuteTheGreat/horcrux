import Foundation

/// URL scheme of console links (`horcrux-console://HOST[:PORT]/VM[?profile=P&user=U]`), shared with the desktop app
/// (horcrux-desktop/src/config.rs `parse_link`): the web UI's "Open in the app" and any page can open one.
public let consoleURLScheme = "horcrux-console"

/// What a `horcrux-console://` link asks for. It never carries a password.
public struct ConsoleLink: Equatable, Sendable {
    /// `https://host[:port]` (links always mean HTTPS).
    public var node: String
    public var vm: String
    public var profile: String?
    public var user: String?

    public init(node: String, vm: String, profile: String? = nil, user: String? = nil) {
        self.node = node
        self.vm = vm
        self.profile = profile
        self.user = user
    }
}

public enum ConsoleLinkError: Error, Equatable, CustomStringConvertible {
    case notAConsoleLink
    case forbiddenParts
    case noVM
    case badVM
    case badHost
    case badEscape
    case parameterNotAllowed(String)

    public var description: String {
        switch self {
        case .notAConsoleLink: return "not a \(consoleURLScheme):// link"
        case .forbiddenParts: return "link has parts a console link never has"
        case .noVM: return "link has no VM"
        case .badVM: return "link's VM is not a VM id"
        case .badHost: return "link's host is not a host"
        case .badEscape: return "bad %-escape in link"
        case let .parameterNotAllowed(k): return "link parameter \"\(k)\" is not allowed"
        }
    }
}

func vmIdOK(_ v: String) -> Bool {
    // a system container's desktop (C6): `ct/<container id>`
    if v.hasPrefix("ct/") {
        let ct = v.dropFirst(3)
        return !ct.isEmpty && ct.utf8.count <= 128 && ct.allSatisfy { ($0.isASCII && ($0.isLetter || $0.isNumber)) || "-_".contains($0) }
    }
    return !v.isEmpty && v.utf8.count <= 128 && v.allSatisfy { ($0.isASCII && ($0.isLetter || $0.isNumber)) || "-_.".contains($0) }
}

func userOK(_ v: String) -> Bool {
    !v.isEmpty && v.utf8.count <= 128 && v.allSatisfy { ($0.isASCII && ($0.isLetter || $0.isNumber)) || "-_.@".contains($0) }
}

func percentDecode(_ v: String) throws -> String {
    let b = Array(v.utf8)
    var out = [UInt8]()
    out.reserveCapacity(b.count)
    var i = 0
    while i < b.count {
        if b[i] == UInt8(ascii: "%"), i + 2 < b.count {
            guard let h = String(bytes: b[(i + 1)...(i + 2)], encoding: .ascii), let x = UInt8(h, radix: 16) else {
                throw ConsoleLinkError.badEscape
            }
            out.append(x)
            i += 3
        } else {
            out.append(b[i])
            i += 1
        }
    }
    guard let s = String(bytes: out, encoding: .utf8) else { throw ConsoleLinkError.badEscape }
    return s
}

/// Parse a console link. Strict, like the desktop app: credentials, fragments, unknown keys or odd characters are
/// refused, because any web page can open such a link.
public func parseConsoleLink(_ url: String) throws -> ConsoleLink {
    let prefix = consoleURLScheme + "://"
    guard url.hasPrefix(prefix) else { throw ConsoleLinkError.notAConsoleLink }
    let rest = String(url.dropFirst(prefix.count))
    if rest.contains("#") || rest.contains("@") || rest.contains("\\") { throw ConsoleLinkError.forbiddenParts }
    let path: Substring, query: Substring
    if let q = rest.firstIndex(of: "?") {
        path = rest[..<q]
        query = rest[rest.index(after: q)...]
    } else {
        path = Substring(rest)
        query = ""
    }
    guard let slash = path.firstIndex(of: "/") else { throw ConsoleLinkError.noVM }
    let hostport = String(path[..<slash])
    var vm = String(path[path.index(after: slash)...])
    // "ct/" is a container prefix with no container, never the VM "ct"
    let container = vm.hasPrefix("ct/")
    while vm.hasSuffix("/") { vm.removeLast() }
    guard vmIdOK(vm), container == vm.hasPrefix("ct/") else { throw ConsoleLinkError.badVM }
    guard !hostport.isEmpty, let c = URLComponents(string: "https://\(hostport)/"), let host = c.host, !host.isEmpty,
          c.user == nil, c.password == nil, c.path == "/"
    else { throw ConsoleLinkError.badHost }
    var link = ConsoleLink(node: "https://\(hostport)", vm: vm)
    for kv in query.split(separator: "&") where !kv.isEmpty {
        let k: String, raw: String
        if let eq = kv.firstIndex(of: "=") {
            k = String(kv[..<eq])
            raw = String(kv[kv.index(after: eq)...])
        } else {
            k = String(kv)
            raw = ""
        }
        let v = try percentDecode(raw)
        switch k {
        case "profile" where ["desktop", "gaming", "console", ""].contains(v):
            link.profile = v
        case "user" where userOK(v):
            link.user = v
        default:
            throw ConsoleLinkError.parameterNotAllowed(k)
        }
    }
    return link
}
