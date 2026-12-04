import Foundation
@testable import HorcruxConsoleKit
import XCTest

/// Records the commands the model gives the core.
final class RecordingFiles: FilesBackend {
    var log: [String] = []
    func filesList(req: Int, path: String) { log.append("list \(req) '\(path)'") }
    func filesUpload(id: Int, localPath: String, guestDir: String) { log.append("up \(id) \((localPath as NSString).lastPathComponent) -> '\(guestDir)'") }
    func filesDownload(id: Int, guestPath: String, localDir: String) { log.append("down \(id) \(guestPath) -> \((localDir as NSString).lastPathComponent)") }
    func filesCancel(id: Int) { log.append("cancel \(id)") }
    func filesPrintDir(_ dir: String) { log.append("print \((dir as NSString).lastPathComponent)") }
}

private func tempDir(_ name: String = UUID().uuidString) -> URL {
    let u = FileManager.default.temporaryDirectory.appendingPathComponent("hxc-files-\(name)", isDirectory: true)
    try? FileManager.default.removeItem(at: u)
    try! FileManager.default.createDirectory(at: u, withIntermediateDirectories: true)
    return u
}

/// A model wired to the synthetic guest: events go straight back in, like the core's `on_files`.
private func wired() -> (FilesModel, SyntheticGuestFiles, URL) {
    let guest = SyntheticGuestFiles()
    let dl = tempDir()
    let model = FilesModel(backend: guest, downloadDir: dl.path)
    guest.emit = { model.handle($0) }
    return (model, guest, dl)
}

final class FileEventTests: XCTestCase {
    func testParsesTheCoresEvents() {
        let listing = #"{"t":"listing","req":3,"path":"Documents","root":"Home","entries":[{"name":"a.txt","dir":false,"size":12,"mtime":5},{"name":"Sub","dir":true,"size":0,"mtime":6}],"error":null}"#
        XCTAssertEqual(FileEvent.parse(listing), .listing(req: 3, path: "Documents", root: "Home", entries: [
            FileEntry(name: "a.txt", dir: false, size: 12, mtime: 5), FileEntry(name: "Sub", dir: true, size: 0, mtime: 6),
        ], error: nil))
        XCTAssertEqual(FileEvent.parse(#"{"t":"listing","req":1,"path":"x","root":"","entries":[],"error":"No such folder"}"#),
                       .listing(req: 1, path: "x", root: "", entries: [], error: "No such folder"))
        XCTAssertEqual(FileEvent.parse(#"{"t":"progress","id":7,"up":true,"name":"f","bytes":10,"size":40}"#),
                       .progress(id: 7, up: true, name: "f", bytes: 10, size: 40))
        XCTAssertEqual(FileEvent.parse(#"{"t":"done","id":7,"up":false,"name":"f","size":40,"path":"/tmp/f"}"#),
                       .done(id: 7, up: false, name: "f", size: 40, path: "/tmp/f"))
        XCTAssertEqual(FileEvent.parse(#"{"t":"failed","id":7,"name":"f","error":"cancelled"}"#), .failed(id: 7, name: "f", error: "cancelled"))
        XCTAssertEqual(FileEvent.parse(#"{"t":"failed","id":7,"name":"f","error":""}"#), .failed(id: 7, name: "f", error: "transfer failed"))
        XCTAssertEqual(FileEvent.parse(#"{"t":"print","id":2147483649,"name":"j.pdf","size":900,"mime":"application/pdf","path":"/p/j.pdf"}"#),
                       .print(id: 2_147_483_649, name: "j.pdf", size: 900, mime: "application/pdf", path: "/p/j.pdf"))
        // a size above 4 GB stays exact
        XCTAssertEqual(FileEvent.parse(#"{"t":"progress","id":1,"up":false,"name":"big","bytes":5000000000,"size":6000000000}"#),
                       .progress(id: 1, up: false, name: "big", bytes: 5_000_000_000, size: 6_000_000_000))
    }

    func testRefusesWhatIsNotAnEvent() {
        XCTAssertNil(FileEvent.parse("not json"))
        XCTAssertNil(FileEvent.parse(#"{"t":"unknown","id":1}"#))
        XCTAssertNil(FileEvent.parse(#"{"t":"done"}"#), "no id")
        XCTAssertNil(FileEvent.parse(#"{"t":"listing"}"#), "no req")
    }

    func testSizesAndHelloFlags() {
        XCTAssertEqual(FileSize.format(0), "0 B")
        XCTAssertEqual(FileSize.format(1023), "1023 B")
        XCTAssertEqual(FileSize.format(1536), "1.5 KB")
        XCTAssertEqual(FileSize.format(5 * 1_048_576), "5.0 MB")
        XCTAssertEqual(FileSize.format(3 * 1_073_741_824), "3.00 GB")
        let s = ConsoleSession(sink: RecordingSink(), clock: { 0 })
        s.handleCtl(helloText())
        XCTAssertNotEqual(s.hello?.files, true, "an older node announces no files")
        s.handleCtl(helloText { $0["files"] = true; $0["print"] = false })
        XCTAssertEqual(s.hello?.files, true)
        XCTAssertEqual(s.hello?.print, false)
    }
}

final class FilesModelTests: XCTestCase {
    func testFoldersFirstThenByNameAndNavigation() {
        let (m, guest, _) = wired()
        m.open("")
        XCTAssertEqual(m.listState, .loaded)
        XCTAssertEqual(m.root, "Home")
        XCTAssertEqual(m.entries.map(\.name), ["Documents", "Pictures", "denied.txt", "notes.txt", "stall-large.bin"],
                       "folders first, then files, each by name (the guest sends them in any order)")
        XCTAssertEqual(m.title, "Home")
        XCTAssertTrue(m.atRoot)
        m.openFolder(m.entries[0])
        XCTAssertEqual(m.path, "Documents")
        XCTAssertEqual(m.entries.map(\.name), ["Reports", "report.txt"])
        XCTAssertEqual(m.title, "Home/Documents")
        m.openFolder(m.entries[0])
        XCTAssertEqual(m.path, "Documents/Reports")
        m.up()
        XCTAssertEqual(m.path, "Documents")
        m.up()
        XCTAssertEqual(m.path, "")
        m.up() // at the root: nothing
        XCTAssertEqual(guest.listings, 5)
        XCTAssertEqual(FilesModel.parent(of: "a/b/c"), "a/b")
        XCTAssertEqual(FilesModel.parent(of: "a"), "")
        XCTAssertEqual(FilesModel.join("", "x"), "x")
        XCTAssertEqual(FilesModel.join("a/b", "x"), "a/b/x")
    }

    func testListingErrorKeepsTheFolderAndRetries() {
        let (m, _, _) = wired()
        m.open("")
        m.open("Nowhere")
        guard case let .failed(e) = m.listState else { return XCTFail("state \(m.listState)") }
        XCTAssertTrue(e.contains("No such folder"), e)
        XCTAssertEqual(m.path, "", "still in the folder before")
        XCTAssertFalse(m.entries.isEmpty)
        m.refresh() // retries the folder that failed
        XCTAssertEqual(guestListingsSeen(m), "failed again")
        m.open("")
        XCTAssertEqual(m.listState, .loaded)
    }

    private func guestListingsSeen(_ m: FilesModel) -> String {
        if case .failed = m.listState { return "failed again" }
        return "\(m.listState)"
    }

    func testAStaleListingIsIgnored() {
        let rec = RecordingFiles()
        let m = FilesModel(backend: rec, downloadDir: "/dl")
        m.open("a")
        m.open("b")
        XCTAssertEqual(rec.log, ["list 1 'a'", "list 2 'b'"])
        m.apply(.listing(req: 1, path: "a", root: "Home", entries: [FileEntry(name: "late", dir: false)], error: nil))
        XCTAssertEqual(m.listState, .loading, "the answer for the folder the user left does not show")
        XCTAssertTrue(m.entries.isEmpty)
        m.apply(.listing(req: 2, path: "b", root: "Home", entries: [FileEntry(name: "x", dir: false)], error: nil))
        XCTAssertEqual(m.path, "b")
        XCTAssertEqual(m.entries.map(\.name), ["x"])
    }

    func testCommandsGoToTheCore() {
        let rec = RecordingFiles()
        let m = FilesModel(backend: rec, downloadDir: "/data/Downloads")
        m.setPrintDir("/data/Printed")
        m.open("Documents")
        m.apply(.listing(req: 1, path: "Documents", root: "Home", entries: [FileEntry(name: "r.txt", dir: false, size: 5)], error: nil))
        m.download(m.entries[0])
        m.upload([URL(fileURLWithPath: "/tmp/up.bin")])
        m.cancel(1)
        XCTAssertEqual(rec.log, ["print Printed", "list 1 'Documents'", "down 1 Documents/r.txt -> Downloads", "up 2 up.bin -> 'Documents'", "cancel 1"])
        XCTAssertEqual(m.transfers.map(\.id), [1, 2], "ids count up from 1 (the core takes them below 2^31)")
    }

    func testUploadIntoTheFolderShownAndCleanup() throws {
        let (m, guest, _) = wired()
        m.open("Documents")
        let tmp = tempDir()
        let f = tmp.appendingPathComponent("hello.txt")
        try Data("hello guest".utf8).write(to: f)
        let g = tmp.appendingPathComponent("second.txt")
        try Data("two".utf8).write(to: g)
        m.upload([f, g], cleanup: true)
        XCTAssertEqual(guest.uploads, ["Documents/hello.txt", "Documents/second.txt"])
        XCTAssertEqual(guest.guestFile("Documents/hello.txt"), Data("hello guest".utf8), "the bytes arrived in the guest")
        XCTAssertEqual(m.transfers.map(\.state), [.done("Documents/hello.txt"), .done("Documents/second.txt")])
        XCTAssertEqual(m.transfers[0].statusText, "Uploaded to Documents")
        XCTAssertTrue(m.entries.contains { $0.name == "hello.txt" && $0.size == 11 }, "the listing shows the new file")
        XCTAssertFalse(FileManager.default.fileExists(atPath: f.path), "the picker's copy is removed once uploaded")
        XCTAssertFalse(FileManager.default.fileExists(atPath: g.path))
    }

    func testUploadWithoutCleanupKeepsTheFileAndAMissingOneFails() throws {
        let (m, _, _) = wired()
        m.open("")
        let f = tempDir().appendingPathComponent("keep.txt")
        try Data("x".utf8).write(to: f)
        m.upload([f])
        XCTAssertTrue(FileManager.default.fileExists(atPath: f.path))
        m.upload([URL(fileURLWithPath: "/nonexistent/none.txt")])
        XCTAssertEqual(m.transfers.last?.state, .failed("Could not read the file"))
    }

    func testDownloadWritesTheFileAndOffersIt() throws {
        let (m, guest, dl) = wired()
        var offered: [Transfer] = []
        m.onDownloaded = { offered.append($0) }
        m.open("")
        m.download(m.entries.first { $0.name == "notes.txt" }!)
        let local = dl.appendingPathComponent("notes.txt")
        XCTAssertEqual(try Data(contentsOf: local), Data("Notes from the guest.\n".utf8))
        XCTAssertEqual(guest.downloads, ["notes.txt"])
        XCTAssertEqual(offered.count, 1)
        XCTAssertEqual(offered.first?.state, .done(local.path))
        XCTAssertEqual(offered.first?.statusText, "Saved to Downloads: notes.txt")
        m.dismiss(offered[0].id)
        XCTAssertTrue(m.transfers.isEmpty)
    }

    func testProgressThenCancel() {
        let (m, guest, dl) = wired()
        m.open("")
        m.download(m.entries.first { $0.name == "stall-large.bin" }!)
        XCTAssertEqual(m.transfers[0].state, .running)
        XCTAssertEqual(m.transfers[0].bytes, 1_000_000)
        XCTAssertEqual(m.transfers[0].size, 2_000_000)
        XCTAssertEqual(m.transfers[0].statusText, "976.6 KB of 1.9 MB")
        m.cancel(m.transfers[0].id)
        XCTAssertEqual(m.transfers[0].state, .failed("Cancelled"))
        XCTAssertEqual(guest.cancels, 1, "the guest was told")
        XCTAssertFalse(FileManager.default.fileExists(atPath: dl.appendingPathComponent("stall-large.bin").path))
        // a second cancel and a late event change nothing
        m.cancel(m.transfers[0].id)
        XCTAssertEqual(guest.cancels, 1)
        m.apply(.done(id: 1, up: false, name: "stall-large.bin", size: 2_000_000, path: "/x"))
        XCTAssertEqual(m.transfers[0].state, .failed("Cancelled"))
    }

    func testFailuresShowTheGuestsReason() {
        let (m, _, _) = wired()
        m.open("")
        m.download(m.entries.first { $0.name == "denied.txt" }!)
        XCTAssertEqual(m.transfers[0].state, .failed("Permission denied"))
        XCTAssertEqual(m.transfers[0].statusText, "Permission denied")
        m.apply(.failed(id: 99, name: "ghost", error: "x")) // unknown id: ignored
        XCTAssertEqual(m.transfers.count, 1)
    }

    func testConnectionLossEndsWhatWaits() {
        let rec = RecordingFiles()
        let m = FilesModel(backend: rec, downloadDir: "/dl")
        m.open("")
        m.reset("The connection to the guest was lost.")
        XCTAssertEqual(m.listState, .failed("The connection to the guest was lost."))
        m.apply(.listing(req: 1, path: "", root: "Home", entries: [FileEntry(name: "a", dir: false, size: 3)], error: nil))
        m.download(m.entries[0])
        m.reset("lost")
        XCTAssertEqual(m.transfers[0].state, .failed("lost"))
    }

    func testPrintJobsLandInThePrintFolder() throws {
        let (m, guest, _) = wired()
        var notified: [PrintJob] = []
        m.onPrint = { notified.append($0) }
        XCTAssertFalse(guest.printJob(name: "early.pdf"), "no print folder yet: nothing is saved")
        let dir = tempDir("printed")
        m.setPrintDir(dir.path)
        XCTAssertEqual(guest.printDirectory, dir.path)
        XCTAssertTrue(guest.printJob(name: "Report.pdf", text: "Report"))
        XCTAssertEqual(m.prints.count, 1)
        XCTAssertEqual(notified, m.prints)
        let job = m.prints[0]
        XCTAssertEqual(job.name, "Report.pdf")
        XCTAssertEqual(job.mime, "application/pdf")
        XCTAssertGreaterThanOrEqual(job.id, 0x8000_0000, "guest-started ids are above the app's")
        let bytes = try Data(contentsOf: URL(fileURLWithPath: job.path))
        XCTAssertEqual(Int64(bytes.count), job.size)
        XCTAssertEqual(bytes.prefix(8), Data("%PDF-1.4".utf8))
        XCTAssertTrue(String(decoding: bytes, as: UTF8.self).contains("startxref"))
        XCTAssertTrue(m.transfers.isEmpty, "a print job is not a transfer")
        m.dismissPrint(job.id)
        XCTAssertTrue(m.prints.isEmpty)
    }

    func testChangeNotificationsFire() {
        let (m, _, _) = wired()
        var n = 0
        m.onChange = { n += 1 }
        m.open("")
        XCTAssertGreaterThanOrEqual(n, 2, "loading, then loaded")
    }
}

final class FilesTransportTests: XCTestCase {
    func testLoopbackHasNoFilesAndADelegateNeedNotCare() {
        let t = LoopbackTransport()
        XCTAssertNil(t.filesBackend)
        final class D: ConsoleTransportDelegate {
            func transport(didReceiveVideo _: Data, time _: Double) {}
            func transport(didReceiveAudio _: [Float], sampleRate _: Double, channels _: Int) {}
            func transport(didReceive _: String, on _: ConsoleChannel) {}
            func transport(didReceive _: Data, on _: ConsoleChannel) {}
            func transport(stateChanged _: ConsoleTransportState) {}
        }
        D().transport(didReceiveFiles: "{}") // default: ignored
    }
}
