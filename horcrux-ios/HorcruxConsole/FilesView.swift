import HorcruxConsoleKit
import PDFKit
import SwiftUI
import UniformTypeIdentifiers
import UIKit

/// A file the app can hand to the share sheet or the previewer.
struct LocalFile: Identifiable, Equatable {
    let url: URL
    var id: String { url.path }
}

/// The Files sheet's and the print notice's model object: wraps the Kit's `FilesModel` for SwiftUI, owns the app folders
/// (Documents/Downloads for what the user fetches, Documents/Printed for the guest's print jobs; both show in the Files
/// app because the app shares its Documents folder).
@MainActor
final class FilesStore: ObservableObject {
    let model: FilesModel
    let downloads: URL
    let printed: URL
    /// A finished download to offer (share sheet / Save to Files).
    @Published var share: LocalFile?

    init(backend: FilesBackend) {
        let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        downloads = docs.appendingPathComponent("Downloads", isDirectory: true)
        printed = docs.appendingPathComponent("Printed", isDirectory: true)
        for d in [downloads, printed] { try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true) }
        model = FilesModel(backend: backend, downloadDir: downloads.path)
        model.onChange = { [weak self] in self?.objectWillChange.send() }
        model.onDownloaded = { [weak self] t in
            guard !QA.noAutoShare, case let .done(p) = t.state else { return }
            self?.share = LocalFile(url: URL(fileURLWithPath: p))
        }
    }

    /// At session start: the guest's print jobs go to the Printed folder.
    func start() { model.setPrintDir(printed.path) }

    func tap(_ e: FileEntry) {
        if e.dir { model.openFolder(e) } else { model.download(e) }
    }

    /// The picker's copies (in the app's temporary folder) are removed once their transfer ends.
    func upload(_ urls: [URL]) { model.upload(urls, cleanup: true) }

    func offer(_ t: Transfer) {
        if case let .done(p) = t.state, !t.up { share = LocalFile(url: URL(fileURLWithPath: p)) }
    }
}

// MARK: Files sheet

struct FilesSheet: View {
    @ObservedObject var store: FilesStore
    @Environment(\.dismiss) private var dismiss
    @State private var picking = false

    private var model: FilesModel { store.model }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    pathBar
                }
                if !model.transfers.isEmpty {
                    Section("Transfers") {
                        ForEach(model.transfers.reversed()) { t in TransferRow(store: store, t: t) }
                    }
                }
                Section("Folder") { listing }
            }
            .navigationTitle("Files")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }.accessibilityIdentifier("files-done")
                }
                ToolbarItemGroup(placement: .primaryAction) {
                    Button { model.refresh() } label: { Image(systemName: "arrow.clockwise") }
                        .accessibilityIdentifier("files-refresh").accessibilityLabel("Refresh")
                    Button { picking = true } label: { Image(systemName: "square.and.arrow.up") }
                        .accessibilityIdentifier("files-upload").accessibilityLabel("Upload files")
                }
            }
        }
        .sheet(isPresented: $picking) {
            DocumentPicker { urls in
                picking = false
                store.upload(urls)
            } onCancel: { picking = false }
                .ignoresSafeArea()
        }
        .sheet(item: $store.share) { f in
            ActivityView(items: [f.url]).ignoresSafeArea().presentationDetents([.medium, .large])
        }
        .onAppear {
            if model.listState == .idle { model.open("") }
            if QA.filesUpload { qaUpload() }
        }
        .accessibilityIdentifier("files-sheet")
    }

    private var pathBar: some View {
        HStack(spacing: 12) {
            Button { model.up() } label: { Image(systemName: "arrow.up.left") }
                .buttonStyle(.borderless)
                .disabled(model.atRoot)
                .accessibilityIdentifier("files-up").accessibilityLabel("Up one folder")
            Text(model.title)
                .font(.callout)
                .lineLimit(3)
                .truncationMode(.head)
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityIdentifier("files-path")
        }
    }

    @ViewBuilder private var listing: some View {
        switch model.listState {
        case .idle, .loading:
            HStack(spacing: 12) {
                ProgressView()
                Text("Loading...").foregroundStyle(.secondary)
            }
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("files-loading")
        case let .failed(e):
            VStack(alignment: .leading, spacing: 8) {
                Label("Could not open the folder", systemImage: "exclamationmark.triangle")
                    .font(.headline)
                Text(e).font(.callout).foregroundStyle(.secondary)
                Button("Try again") { model.refresh() }
                    .buttonStyle(.bordered)
                    .accessibilityIdentifier("files-retry")
            }
            .accessibilityIdentifier("files-error")
        case .loaded:
            if model.entries.isEmpty {
                ContentUnavailableView {
                    Label("This folder is empty", systemImage: "folder")
                } description: {
                    Text("Upload files with the button at the top right.")
                }
                .listRowBackground(Color.clear)
                .accessibilityIdentifier("files-empty")
            } else {
                ForEach(model.entries) { e in
                    Button { store.tap(e) } label: {
                        HStack(spacing: 12) {
                            Image(systemName: e.dir ? "folder.fill" : "doc").foregroundStyle(Color.accentColor)
                            Text(e.name).foregroundStyle(.primary).lineLimit(3)
                            Spacer(minLength: 8)
                            if e.dir {
                                Image(systemName: "chevron.right").font(.footnote).foregroundStyle(.tertiary)
                            } else {
                                Text(FileSize.format(e.size)).font(.callout).foregroundStyle(.secondary)
                            }
                        }
                        .contentShape(Rectangle())
                    }
                    .accessibilityIdentifier("files-entry-\(e.name)")
                    .accessibilityHint(e.dir ? "Opens the folder" : "Downloads the file")
                }
            }
        }
    }

    /// UI-test hook (launch argument -qaFilesUpload): the same path as the picker's result, with a generated file.
    private func qaUpload() {
        let u = FileManager.default.temporaryDirectory.appendingPathComponent("qa-upload.txt")
        try? Data("uploaded by the UI test\n".utf8).write(to: u)
        store.upload([u])
    }
}

struct TransferRow: View {
    @ObservedObject var store: FilesStore
    let t: Transfer

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: t.up ? "arrow.up.circle" : "arrow.down.circle").foregroundStyle(Color.accentColor)
                Text(t.name).font(.body).lineLimit(2)
                Spacer(minLength: 8)
                if t.running {
                    Button("Cancel", role: .cancel) { store.model.cancel(t.id) }
                        .buttonStyle(.bordered)
                        .accessibilityIdentifier("files-cancel-\(t.name)")
                }
            }
            if t.running { ProgressView(value: t.size > 0 ? min(1, Double(t.bytes) / Double(t.size)) : 0) }
            Text(t.statusText)
                .font(.footnote)
                .foregroundStyle(isFailed ? Color.red : Color.secondary)
                .accessibilityIdentifier("files-xfer-status-\(t.name)")
            if !t.running {
                HStack(spacing: 12) {
                    if !t.up, case .done = t.state {
                        Button("Share") { store.offer(t) }
                            .buttonStyle(.bordered)
                            .accessibilityIdentifier("files-share-\(t.name)")
                    }
                    Button("Dismiss") { store.model.dismiss(t.id) }
                        .buttonStyle(.bordered)
                        .accessibilityIdentifier("files-dismiss-\(t.name)")
                }
            }
        }
        .padding(.vertical, 2)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("files-xfer-\(t.name)")
    }

    private var isFailed: Bool {
        if case .failed = t.state { return true }
        return false
    }
}

// MARK: Print notice

/// The guest printed: a notice over the console with Preview, Print (AirPrint) and Share.
struct PrintNotice: View {
    @ObservedObject var store: FilesStore
    let job: PrintJob
    @State private var preview: LocalFile?
    @State private var share: LocalFile?

    private var url: URL { URL(fileURLWithPath: job.path) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label {
                Text("Printed in the guest: \(job.name) (\(FileSize.format(job.size)))").font(.subheadline).lineLimit(3)
            } icon: {
                Image(systemName: "printer")
            }
            .accessibilityIdentifier("print-title")
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) { buttons }
                VStack(alignment: .leading, spacing: 8) { buttons }
            }
        }
        .padding(12)
        .frame(maxWidth: 520, alignment: .leading)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(.separator))
        .padding(.horizontal, 12)
        .padding(.top, 8)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("print-notice")
        .sheet(item: $preview) { file in
            PrintPreview(title: file.url.lastPathComponent, document: PDFDocument(url: file.url))
        }
        .sheet(item: $share) { f in
            ActivityView(items: [f.url]).ignoresSafeArea().presentationDetents([.medium, .large])
        }
    }

    @ViewBuilder private var buttons: some View {
        Button("Preview") { preview = LocalFile(url: url) }.accessibilityIdentifier("print-preview")
        Button("Print") { Self.printFile(url) }.accessibilityIdentifier("print-print")
        Button("Share") { share = LocalFile(url: url) }.accessibilityIdentifier("print-share")
        Button("Dismiss", role: .cancel) { store.model.dismissPrint(job.id) }.accessibilityIdentifier("print-dismiss")
    }

    static func printFile(_ url: URL) {
        guard UIPrintInteractionController.canPrint(url) else { return }
        let info = UIPrintInfo(dictionary: nil)
        info.outputType = .general
        info.jobName = url.lastPathComponent
        let c = UIPrintInteractionController.shared
        c.printInfo = info
        c.printingItem = url
        c.present(animated: true, completionHandler: nil)
    }
}

/// An app-owned sheet keeps Done and the return to the print notice in the console's accessibility hierarchy.
private struct PrintPreview: View {
    @Environment(\.dismiss) private var dismiss
    let title: String
    let document: PDFDocument?

    var body: some View {
        NavigationStack {
            Group {
                if let document, document.pageCount > 0, !document.isLocked {
                    PrintedPDFView(document: document)
                        .accessibilityElement(children: .contain)
                        .accessibilityIdentifier("print-preview-document")
                } else {
                    ContentUnavailableView("Preview unavailable", systemImage: "doc",
                                           description: Text("This PDF could not be opened."))
                }
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                        .accessibilityIdentifier("print-preview-done")
                }
            }
        }
    }
}

private struct PrintedPDFView: UIViewRepresentable {
    let document: PDFDocument

    func makeUIView(context: Context) -> PDFView {
        let view = PDFView()
        view.backgroundColor = .systemBackground
        return view
    }

    func updateUIView(_ view: PDFView, context: Context) {
        if view.document !== document {
            view.document = document
            view.autoScales = true
        }
    }
}

// MARK: UIKit pieces

/// The system share sheet (Save to Files, AirDrop, Open In...).
struct ActivityView: UIViewControllerRepresentable {
    let items: [Any]
    func makeUIViewController(context _: Context) -> UIActivityViewController { UIActivityViewController(activityItems: items, applicationActivities: nil) }
    func updateUIViewController(_: UIActivityViewController, context _: Context) {}
}

/// The system document picker, several files at once, each copied into the app first (so the core can read them without
/// security-scoped access and the picked file is never touched).
struct DocumentPicker: UIViewControllerRepresentable {
    let onPick: ([URL]) -> Void
    let onCancel: () -> Void

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        let p = UIDocumentPickerViewController(forOpeningContentTypes: [.item], asCopy: true)
        p.allowsMultipleSelection = true
        p.delegate = context.coordinator
        return p
    }

    func updateUIViewController(_: UIDocumentPickerViewController, context _: Context) {}
    func makeCoordinator() -> Coordinator { Coordinator(self) }

    final class Coordinator: NSObject, UIDocumentPickerDelegate {
        let parent: DocumentPicker
        init(_ p: DocumentPicker) { parent = p }
        func documentPicker(_: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) { parent.onPick(urls) }
        func documentPickerWasCancelled(_: UIDocumentPickerViewController) { parent.onCancel() }
    }
}
