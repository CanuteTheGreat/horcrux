import Foundation

/// File and drive transfer and the guest printer (phase C5), platform-neutral. The shared Rust client core
/// (crates/horcrux-console-client/src/files.rs) speaks the node's `files` channel and reports to the app as JSON
/// events; the app drives it through `FilesBackend`. `FilesModel` is the state machine behind the Files sheet
/// (folder, listing, transfers, print jobs); `SyntheticGuestFiles` is a guest file system in memory that answers like the
/// core does, so the whole flow is tested without a node.

public struct FileEntry: Equatable, Sendable, Identifiable {
    public var name: String
    public var dir: Bool
    public var size: Int64
    public var mtime: Int64
    public var id: String { (dir ? "d:" : "f:") + name }

    public init(name: String, dir: Bool, size: Int64 = 0, mtime: Int64 = 0) {
        self.name = name
        self.dir = dir
        self.size = size
        self.mtime = mtime
    }
}

/// What the core reports (`on_files`, JSON with a `t` tag).
public enum FileEvent: Equatable, Sendable {
    case listing(req: Int, path: String, root: String, entries: [FileEntry], error: String?)
    case progress(id: Int, up: Bool, name: String, bytes: Int64, size: Int64)
    case done(id: Int, up: Bool, name: String, size: Int64, path: String)
    case failed(id: Int, name: String, error: String)
    case print(id: Int, name: String, size: Int64, mime: String, path: String)

    public static func parse(_ text: String) -> FileEvent? {
        guard let o = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
              let t = o["t"] as? String else { return nil }
        let int = { (k: String) -> Int? in (o[k] as? NSNumber)?.intValue }
        let big = { (k: String) -> Int64 in (o[k] as? NSNumber)?.int64Value ?? 0 }
        let str = { (k: String) -> String in o[k] as? String ?? "" }
        switch t {
        case "listing":
            guard let req = int("req") else { return nil }
            var entries: [FileEntry] = []
            for e in (o["entries"] as? [[String: Any]]) ?? [] {
                guard let name = e["name"] as? String else { continue }
                entries.append(FileEntry(name: name, dir: (e["dir"] as? Bool) ?? false,
                                         size: (e["size"] as? NSNumber)?.int64Value ?? 0,
                                         mtime: (e["mtime"] as? NSNumber)?.int64Value ?? 0))
            }
            let err = (o["error"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            return .listing(req: req, path: str("path"), root: str("root"), entries: entries, error: err)
        case "progress":
            guard let id = int("id") else { return nil }
            return .progress(id: id, up: (o["up"] as? Bool) ?? false, name: str("name"), bytes: big("bytes"), size: big("size"))
        case "done":
            guard let id = int("id") else { return nil }
            return .done(id: id, up: (o["up"] as? Bool) ?? false, name: str("name"), size: big("size"), path: str("path"))
        case "failed":
            guard let id = int("id") else { return nil }
            let e = str("error")
            return .failed(id: id, name: str("name"), error: e.isEmpty ? "transfer failed" : e)
        case "print":
            guard let id = int("id") else { return nil }
            return .print(id: id, name: str("name"), size: big("size"), mime: str("mime"), path: str("path"))
        default:
            return nil
        }
    }
}

/// The commands the app gives the core (`files_*` on the session). Ids are below 2^31.
public protocol FilesBackend: AnyObject {
    func filesList(req: Int, path: String)
    func filesUpload(id: Int, localPath: String, guestDir: String)
    func filesDownload(id: Int, guestPath: String, localDir: String)
    func filesCancel(id: Int)
    func filesPrintDir(_ dir: String)
}

public enum FileSize {
    /// The web client's format: B, KB, MB, GB.
    public static func format(_ n: Int64) -> String {
        if n < 1024 { return "\(n) B" }
        if n < 1_048_576 { return String(format: "%.1f KB", Double(n) / 1024) }
        if n < 1_073_741_824 { return String(format: "%.1f MB", Double(n) / 1_048_576) }
        return String(format: "%.2f GB", Double(n) / 1_073_741_824)
    }
}

public enum ListState: Equatable, Sendable {
    case idle, loading, loaded
    case failed(String)
}

public enum TransferState: Equatable, Sendable {
    case running
    /// Upload: the path in the guest; download: the local file.
    case done(String)
    case failed(String)
}

public struct Transfer: Equatable, Identifiable, Sendable {
    public var id: Int
    public var up: Bool
    public var name: String
    public var bytes: Int64
    public var size: Int64
    public var state: TransferState
    /// Upload: the guest folder; download: the guest path.
    public var remote: String

    public var running: Bool { state == .running }
    /// The status line: "1.0 MB of 2.0 MB", "Uploaded to Documents", "Saved to Downloads", the error.
    public var statusText: String {
        switch state {
        case .running:
            return size > 0 ? "\(FileSize.format(bytes)) of \(FileSize.format(size))" : (up ? "Starting upload..." : "Starting download...")
        case let .done(path):
            return up ? "Uploaded to " + (remote.isEmpty ? "the home folder" : remote) : "Saved to Downloads: " + (path.split(separator: "/").last.map(String.init) ?? name)
        case let .failed(e):
            return e
        }
    }
}

public struct PrintJob: Equatable, Identifiable, Sendable {
    public var id: Int
    public var name: String
    public var size: Int64
    public var mime: String
    public var path: String
}

/// The Files sheet's state. Main-thread only (the app hops there). `onChange` fires after every change.
public final class FilesModel {
    public private(set) var path = ""
    public private(set) var root = ""
    public private(set) var entries: [FileEntry] = []
    public private(set) var listState: ListState = .idle
    public private(set) var transfers: [Transfer] = []
    public private(set) var prints: [PrintJob] = []

    public var onChange: (() -> Void)?
    /// A download the user asked for is a local file now: offer it (share sheet, Save to Files).
    public var onDownloaded: ((Transfer) -> Void)?
    public var onPrint: ((PrintJob) -> Void)?

    private let backend: FilesBackend
    private let downloadDir: String
    private var nextId = 1
    private var nextReq = 1
    private var currentReq = -1
    private var wanted = ""
    private var cleanup: [Int: URL] = [:]

    public init(backend: FilesBackend, downloadDir: String) {
        self.backend = backend
        self.downloadDir = downloadDir
    }

    /// Where the guest's print jobs are saved (call at session start).
    public func setPrintDir(_ dir: String) { backend.filesPrintDir(dir) }

    // MARK: folders

    public static func join(_ dir: String, _ name: String) -> String { dir.isEmpty ? name : dir + "/" + name }

    public static func parent(of path: String) -> String {
        var parts = path.split(separator: "/").map(String.init)
        if !parts.isEmpty { parts.removeLast() }
        return parts.joined(separator: "/")
    }

    public var atRoot: Bool { path.isEmpty }

    /// The path as the sheet shows it: the root's name, then the folders.
    public var title: String {
        let r = root.isEmpty ? "Home" : root
        return path.isEmpty ? r : r + "/" + path
    }

    public func open(_ folder: String) {
        wanted = folder
        listState = .loading
        currentReq = nextReq
        nextReq += 1
        changed()
        backend.filesList(req: currentReq, path: folder)
    }

    public func openFolder(_ e: FileEntry) { if e.dir { open(Self.join(path, e.name)) } }
    public func up() { if !atRoot { open(Self.parent(of: path)) } }
    /// Lists the folder again; after an error, the folder that failed.
    public func refresh() {
        if case .failed = listState { open(wanted) } else { open(path) }
    }

    // MARK: transfers

    /// Upload local files into the folder shown. `cleanup`: delete each local copy once its transfer ends (the picker's
    /// copies in the app's temporary folder).
    public func upload(_ urls: [URL], cleanup remove: Bool = false) {
        for u in urls {
            let id = takeId()
            let size = Self.fileSize(u)
            transfers.append(Transfer(id: id, up: true, name: u.lastPathComponent, bytes: 0, size: size, state: .running, remote: path))
            if remove { cleanup[id] = u }
            changed()
            backend.filesUpload(id: id, localPath: u.path, guestDir: path)
        }
    }

    public func download(_ e: FileEntry) {
        guard !e.dir else { return }
        let id = takeId()
        let guestPath = Self.join(path, e.name)
        transfers.append(Transfer(id: id, up: false, name: e.name, bytes: 0, size: e.size, state: .running, remote: guestPath))
        changed()
        backend.filesDownload(id: id, guestPath: guestPath, localDir: downloadDir)
    }

    public func cancel(_ id: Int) {
        guard let i = transfers.firstIndex(where: { $0.id == id }), transfers[i].running else { return }
        transfers[i].state = .failed("Cancelled")
        removeCopy(id)
        changed()
        backend.filesCancel(id: id)
    }

    public func dismiss(_ id: Int) {
        transfers.removeAll { $0.id == id && !$0.running }
        changed()
    }

    public func dismissPrint(_ id: Int) {
        prints.removeAll { $0.id == id }
        changed()
    }

    /// The session ended or the connection dropped: nothing is waiting for an answer any more.
    public func reset(_ why: String) {
        if listState == .loading { listState = .failed(why) }
        for i in transfers.indices where transfers[i].running {
            transfers[i].state = .failed(why)
            removeCopy(transfers[i].id)
        }
        changed()
    }

    // MARK: events

    public func handle(_ json: String) {
        guard let e = FileEvent.parse(json) else { return }
        apply(e)
    }

    public func apply(_ e: FileEvent) {
        switch e {
        case let .listing(req, p, r, list, error):
            guard req == currentReq else { return } // an answer to a folder the user already left
            if let error {
                listState = .failed(error)
            } else {
                path = p
                root = r
                entries = Self.sorted(list)
                listState = .loaded
            }
        case let .progress(id, _, name, bytes, size):
            guard let i = index(id), transfers[i].running else { return }
            transfers[i].bytes = bytes
            if size > 0 { transfers[i].size = size }
            if !name.isEmpty { transfers[i].name = name }
        case let .done(id, up, _, size, p):
            guard let i = index(id), transfers[i].running else { return }
            transfers[i].state = .done(p)
            transfers[i].bytes = size
            if size > 0 { transfers[i].size = size }
            removeCopy(id)
            if up {
                // the folder shown has a new file
                if listState == .loaded, transfers[i].remote == path { refresh() }
            } else {
                let t = transfers[i]
                changed()
                onDownloaded?(t)
                return
            }
        case let .failed(id, _, error):
            guard let i = index(id), transfers[i].running else { return }
            transfers[i].state = .failed(error.prefix(1).uppercased() + error.dropFirst())
            removeCopy(id)
        case let .print(id, name, size, mime, p):
            let job = PrintJob(id: id, name: name, size: size, mime: mime.isEmpty ? "application/pdf" : mime, path: p)
            prints.append(job)
            changed()
            onPrint?(job)
            return
        }
        changed()
    }

    // MARK: helpers

    public static func sorted(_ list: [FileEntry]) -> [FileEntry] {
        list.sorted { a, b in
            if a.dir != b.dir { return a.dir }
            let x = a.name.lowercased(), y = b.name.lowercased()
            return x == y ? a.name < b.name : x < y
        }
    }

    static func fileSize(_ u: URL) -> Int64 {
        let v = (try? FileManager.default.attributesOfItem(atPath: u.path))?[.size]
        if let n = v as? NSNumber { return n.int64Value }
        if let n = v as? UInt64 { return Int64(n) }
        if let n = v as? Int { return Int64(n) }
        return 0
    }

    private func takeId() -> Int {
        defer { nextId += 1 }
        return nextId
    }

    private func index(_ id: Int) -> Int? { transfers.firstIndex { $0.id == id } }

    private func removeCopy(_ id: Int) {
        if let u = cleanup.removeValue(forKey: id) { try? FileManager.default.removeItem(at: u) }
    }

    private func changed() { onChange?() }
}
