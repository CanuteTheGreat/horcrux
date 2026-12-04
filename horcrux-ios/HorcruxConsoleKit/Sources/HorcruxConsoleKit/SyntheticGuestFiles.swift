import Foundation

/// A guest's file system in memory that answers the app's `files_*` commands the way the shared client core does
/// (same JSON events as crates/horcrux-console-client/src/files.rs), for the Kit's tests and the app's synthetic node.
/// Special names make the failure paths reproducible: a file whose name starts with `stall` sends half of its bytes and
/// then waits (until cancelled), `denied.txt` fails with "permission denied". Events go out through `emit`, on the
/// calling thread (the synthetic node hops to the main thread itself).
public final class SyntheticGuestFiles: FilesBackend, @unchecked Sendable {
    public var emit: (String) -> Void = { _ in }
    private let lock = NSLock()
    private var files: [String: Data] = [:]
    private var dirs: Set<String> = ["Documents", "Documents/Reports", "Pictures"]
    private var stalled: [Int: (name: String, up: Bool)] = [:]
    private var printDir: String?
    private var printId = 0x8000_0000

    // what the guest saw (the receiving side, for the tests)
    public private(set) var uploads: [String] = []
    public private(set) var downloads: [String] = []
    public private(set) var cancels = 0
    public private(set) var listings = 0

    public init() {
        files["notes.txt"] = Data("Notes from the guest.\n".utf8)
        files["Documents/report.txt"] = Data("Quarterly report, draft.\n".utf8)
        files["Documents/Reports/q3.txt"] = Data("Q3 numbers.\n".utf8)
        files["Pictures/cat.txt"] = Data("(a picture of a cat)\n".utf8)
        files["stall-large.bin"] = Data(count: 2_000_000)
        files["denied.txt"] = Data("secret".utf8)
    }

    public var guestPaths: [String] {
        lock.lock()
        defer { lock.unlock() }
        return files.keys.sorted()
    }

    public func guestFile(_ path: String) -> Data? {
        lock.lock()
        defer { lock.unlock() }
        return files[path]
    }

    static func norm(_ p: String) -> String { p.split(separator: "/").joined(separator: "/") }

    private func send(_ o: [String: Any]) {
        let d = (try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys])) ?? Data("{}".utf8)
        emit(String(decoding: d, as: UTF8.self))
    }

    // MARK: FilesBackend

    public func filesList(req: Int, path: String) {
        let p = Self.norm(path)
        lock.lock()
        listings += 1
        let exists = p.isEmpty || dirs.contains(p)
        var entries: [[String: Any]] = []
        if exists {
            let prefix = p.isEmpty ? "" : p + "/"
            for d in dirs where d.hasPrefix(prefix) && !d.dropFirst(prefix.count).contains("/") && d != p {
                entries.append(["name": String(d.dropFirst(prefix.count)), "dir": true, "size": 0, "mtime": 1_700_000_000])
            }
            for (f, data) in files where f.hasPrefix(prefix) && !f.dropFirst(prefix.count).contains("/") {
                entries.append(["name": String(f.dropFirst(prefix.count)), "dir": false, "size": data.count, "mtime": 1_700_000_000])
            }
        }
        lock.unlock()
        // the core sends the node's order: not sorted, the app sorts
        entries.shuffle()
        send(["t": "listing", "req": req, "path": exists ? p : path, "root": "Home", "entries": entries,
              "error": exists ? NSNull() : "No such folder: " + path])
    }

    public func filesUpload(id: Int, localPath: String, guestDir: String) {
        let name = (localPath as NSString).lastPathComponent
        guard let data = FileManager.default.contents(atPath: localPath) else {
            send(["t": "failed", "id": id, "name": name, "error": "could not read the file"])
            return
        }
        let size = data.count
        if name.hasPrefix("stall") {
            lock.lock()
            stalled[id] = (name, true)
            lock.unlock()
            send(["t": "progress", "id": id, "up": true, "name": name, "bytes": size / 2, "size": size])
            return
        }
        let dir = Self.norm(guestDir)
        let target = dir.isEmpty ? name : dir + "/" + name
        lock.lock()
        files[target] = data
        uploads.append(target)
        lock.unlock()
        send(["t": "progress", "id": id, "up": true, "name": name, "bytes": size / 2, "size": size])
        send(["t": "done", "id": id, "up": true, "name": name, "size": size, "path": target])
    }

    public func filesDownload(id: Int, guestPath: String, localDir: String) {
        let p = Self.norm(guestPath)
        let name = (p as NSString).lastPathComponent
        lock.lock()
        let data = files[p]
        lock.unlock()
        guard let data else {
            send(["t": "failed", "id": id, "name": name, "error": "no such file"])
            return
        }
        if name == "denied.txt" {
            send(["t": "failed", "id": id, "name": name, "error": "permission denied"])
            return
        }
        if name.hasPrefix("stall") {
            lock.lock()
            stalled[id] = (name, false)
            lock.unlock()
            send(["t": "progress", "id": id, "up": false, "name": name, "bytes": data.count / 2, "size": data.count])
            return
        }
        do {
            try FileManager.default.createDirectory(atPath: localDir, withIntermediateDirectories: true)
            let dest = (localDir as NSString).appendingPathComponent(name)
            try data.write(to: URL(fileURLWithPath: dest), options: .atomic)
            lock.lock()
            downloads.append(p)
            lock.unlock()
            send(["t": "progress", "id": id, "up": false, "name": name, "bytes": data.count / 2, "size": data.count])
            send(["t": "done", "id": id, "up": false, "name": name, "size": data.count, "path": dest])
        } catch {
            send(["t": "failed", "id": id, "name": name, "error": error.localizedDescription])
        }
    }

    public func filesCancel(id: Int) {
        lock.lock()
        let s = stalled.removeValue(forKey: id)
        if s != nil { cancels += 1 }
        lock.unlock()
        if let s { send(["t": "failed", "id": id, "name": s.name, "error": "cancelled"]) }
    }

    public func filesPrintDir(_ dir: String) {
        lock.lock()
        printDir = dir
        lock.unlock()
    }

    public var printDirectory: String? {
        lock.lock()
        defer { lock.unlock() }
        return printDir
    }

    /// The guest prints: a one-page PDF lands in the print folder and the core says so. Returns false without a folder.
    @discardableResult
    public func printJob(name: String, text: String = "Printed in the guest") -> Bool {
        lock.lock()
        let dir = printDir
        printId += 1
        let id = printId
        lock.unlock()
        guard let dir else { return false }
        let pdf = Self.pdf(text)
        do {
            try FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
            let dest = (dir as NSString).appendingPathComponent(name)
            try pdf.write(to: URL(fileURLWithPath: dest), options: .atomic)
            send(["t": "print", "id": id, "name": name, "size": pdf.count, "mime": "application/pdf", "path": dest])
            return true
        } catch {
            send(["t": "failed", "id": id, "name": name, "error": error.localizedDescription])
            return false
        }
    }

    /// A valid one-page PDF (with a cross-reference table) showing `text`.
    public static func pdf(_ text: String) -> Data {
        let safe = text.replacingOccurrences(of: "\\", with: "").replacingOccurrences(of: "(", with: "").replacingOccurrences(of: ")", with: "")
        let content = "BT /F1 24 Tf 72 700 Td (\(safe)) Tj ET"
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
            "<< /Length \(content.utf8.count) >>\nstream\n\(content)\nendstream",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ]
        var out = Data("%PDF-1.4\n".utf8)
        var offsets: [Int] = []
        for (i, o) in objs.enumerated() {
            offsets.append(out.count)
            out.append(Data("\(i + 1) 0 obj\n\(o)\nendobj\n".utf8))
        }
        let xref = out.count
        var tail = "xref\n0 \(objs.count + 1)\n0000000000 65535 f \n"
        for o in offsets { tail += String(format: "%010d 00000 n \n", o) }
        tail += "trailer\n<< /Size \(objs.count + 1) /Root 1 0 R >>\nstartxref\n\(xref)\n%%EOF\n"
        out.append(Data(tail.utf8))
        return out
    }
}
