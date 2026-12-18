#if canImport(HorcruxClientCore)
import CryptoKit
import Foundation
import SwiftUI
import UniformTypeIdentifiers

struct GuestFile: Decodable, Identifiable {
    let name: String
    let dir: Bool
    let size: UInt64?
    var id: String { name }
}

@MainActor
final class GuestFiles: ObservableObject {
    private struct Event: Decodable {
        let t: String
        var req: UInt32?
        var id: UInt32?
        var path: String?
        var entries: [GuestFile]?
        var error: String?
        var bytes: UInt64?
        var size: UInt64?
    }

    struct Transfer: Identifiable {
        let id: UInt32
        let name: String
        var status = "Waiting…"
        var download: URL?
        var upload: URL?
        var proof: String?
    }

    @Published private(set) var path = ""
    @Published private(set) var entries: [GuestFile] = []
    @Published private(set) var transfers: [Transfer] = []
    @Published var error: String?
    @Published private(set) var loading = false
    private var serial: UInt32 = 0
    private var listing: UInt32?
    private let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
    weak var core: CoreTransport?

    private func nextID() -> UInt32 {
        serial = serial % 0x7fff_fffe + 1
        return serial
    }

    func list(_ path: String) {
        let req = nextID()
        error = nil
        loading = true
        listing = req
        if core?.withSession({ $0.filesList(req: req, path: path) }) != true {
            listing = nil
            loading = false
            error = "The console is disconnected."
        }
    }

    func open(_ entry: GuestFile) {
        let guestPath = path.isEmpty ? entry.name : "\(path)/\(entry.name)"
        if entry.dir { list(guestPath); return }
        let id = nextID()
        do {
            let dest = directory.appendingPathComponent("downloads", isDirectory: true)
            try FileManager.default.createDirectory(at: dest, withIntermediateDirectories: true)
            guard core?.withSession({ $0.filesDownload(id: id, guestPath: guestPath, localDir: dest.path) }) == true else {
                error = "The console is disconnected."
                return
            }
            transfers.append(Transfer(id: id, name: entry.name))
        } catch {
            self.error = error.localizedDescription
        }
    }

    func upload(_ source: URL) async {
        let id = nextID()
        let guestDir = path
        let staging = directory.appendingPathComponent("upload-\(id)", isDirectory: true)
        let copy = staging.appendingPathComponent(source.lastPathComponent)
        do {
            try await Task.detached {
                let scoped = source.startAccessingSecurityScopedResource()
                defer { if scoped { source.stopAccessingSecurityScopedResource() } }
                try FileManager.default.createDirectory(at: staging, withIntermediateDirectories: true)
                try FileManager.default.copyItem(at: source, to: copy)
            }.value
            guard core?.withSession({ $0.filesUpload(id: id, localPath: copy.path, guestDir: guestDir) }) == true else {
                try? FileManager.default.removeItem(at: staging)
                error = "The console is disconnected."
                return
            }
            transfers.append(Transfer(id: id, name: copy.lastPathComponent, upload: staging))
        } catch {
            try? FileManager.default.removeItem(at: staging)
            self.error = error.localizedDescription
        }
    }

    func receive(_ json: String) {
        guard let event = try? JSONDecoder().decode(Event.self, from: Data(json.utf8)) else { return }
        if event.t == "listing", let req = event.req, req == listing {
            listing = nil
            loading = false
            error = event.error
            if event.error == nil {
                path = event.path ?? ""
                entries = (event.entries ?? []).sorted {
                    ($0.dir ? 0 : 1, $0.name) < ($1.dir ? 0 : 1, $1.name)
                }
            }
            return
        }
        guard let index = transfers.firstIndex(where: { $0.id == event.id }) else { return }
        switch event.t {
        case "progress":
            transfers[index].status = "\(event.bytes ?? 0) / \(event.size ?? 0) bytes"
        case "done", "failed":
            transfers[index].status = event.error ?? "Complete"
            if let staging = transfers[index].upload {
                try? FileManager.default.removeItem(at: staging)
            } else if event.t == "done", let local = event.path {
                let url = URL(fileURLWithPath: local)
                transfers[index].download = url
                if ProcessInfo.processInfo.environment["HXC_QA_FILES"] == "1", QA.node != nil,
                   let data = try? Data(contentsOf: url) {
                    transfers[index].proof = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
                }
            }
        default:
            break
        }
    }

    func disconnect() {
        core = nil
        try? FileManager.default.removeItem(at: directory)
    }
}

struct FilesView: View {
    @ObservedObject var files: GuestFiles
    @Environment(\.dismiss) private var dismiss
    @State private var picking = false

    var body: some View {
        NavigationStack {
            List {
                Section(files.path.isEmpty ? "/" : "/\(files.path)") {
                    if !files.path.isEmpty {
                        Button("Parent folder") {
                            files.list(files.path.split(separator: "/").dropLast().joined(separator: "/"))
                        }.disabled(files.loading)
                    }
                    if files.loading { ProgressView() }
                    if let error = files.error { Text(error).foregroundStyle(.red) }
                    if !files.loading && files.error == nil && files.entries.isEmpty { Text("Folder is empty") }
                    ForEach(files.entries) { entry in
                        Button { files.open(entry) } label: {
                            Label(entry.name, systemImage: entry.dir ? "folder" : "arrow.down.circle")
                        }.disabled(files.loading)
                    }
                }
                if !files.transfers.isEmpty {
                    Section("Transfers") {
                        ForEach(files.transfers) { transfer in
                            VStack(alignment: .leading) {
                                Text(transfer.name)
                                Text(transfer.status).font(.caption).foregroundStyle(.secondary)
                                    .accessibilityIdentifier("transfer-\(transfer.name)")
                                if let url = transfer.download {
                                    ShareLink(item: url) { Label("Save or share", systemImage: "square.and.arrow.up") }
                                        .accessibilityIdentifier("download-\(transfer.name)")
                                        .accessibilityValue(transfer.proof ?? "")
                                }
                            }
                        }
                    }
                }
            }
            .navigationTitle("Guest Files")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } }
                ToolbarItemGroup(placement: .primaryAction) {
                    Button("Refresh") { files.list(files.path) }.disabled(files.loading)
                    Button("Upload") { pickUpload() }.disabled(files.loading)
                }
            }
            .task { files.list(files.path) }
            .fileImporter(isPresented: $picking, allowedContentTypes: [.data]) { result in
                switch result {
                case let .success(url): Task { await files.upload(url) }
                case let .failure(error): files.error = error.localizedDescription
                }
            }
        }
    }
    private func pickUpload() {
        if ProcessInfo.processInfo.environment["HXC_QA_FILES"] == "1", QA.node != nil {
            let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
            let fixture = folder.appendingPathComponent("ios-upload.txt")
            do {
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
                try Data("Horcrux iOS upload fixture\n".utf8).write(to: fixture)
                Task {
                    await files.upload(fixture)
                    try? FileManager.default.removeItem(at: folder)
                }
            } catch {
                files.error = error.localizedDescription
            }
        } else {
            picking = true
        }
    }

}
#endif
