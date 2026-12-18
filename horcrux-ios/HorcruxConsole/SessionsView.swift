#if canImport(HorcruxClientCore)
import HorcruxClientCore
import HorcruxConsoleKit
import SwiftUI

struct SessionsView: View {
    let target: ConsoleTarget
    let title: String
    @Environment(\.dismiss) private var dismiss
    @State private var rows: [SessionRow] = []
    @State private var selected: SessionRow?
    @State private var busy = true
    @State private var error: String?

    var body: some View {
        NavigationStack {
            List {
                if let error { Text(error).foregroundStyle(.red) }
                if busy { ProgressView() }
                else if rows.isEmpty && error == nil { Text("No active console sessions") }
                ForEach(rows, id: \.id) { row in
                    Button {
                        selected = row
                    } label: {
                        VStack(alignment: .leading) {
                            Text(row.user)
                            Text("\(row.profile) · \(row.connected ? "Connected" : "Connecting")")
                            Text(row.started).font(.caption)
                        }
                    }
                    .disabled(busy)
                    .accessibilityIdentifier("session-\(row.id)")
                }
            }
            .navigationTitle("\(title) sessions")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Close") { dismiss() } }
                ToolbarItem(placement: .primaryAction) {
                    Button("Refresh") { Task { await load() } }.disabled(busy)
                }
            }
            .alert("End console session?", isPresented: Binding(
                get: { selected != nil }, set: { if !$0 { selected = nil } }), presenting: selected
            ) { row in
                Button("End session", role: .destructive) { Task { await load(ending: row.id) } }
                Button("Cancel", role: .cancel) {}
            } message: { row in
                Text("Disconnect \(row.user) from this VM?")
            }
        }
        .task { await load() }
    }

    private func load(ending id: String? = nil) async {
        busy = true
        error = nil
        defer { busy = false }
        let params = target
        do {
            rows = try await Task.detached {
                let node = try CoreTransport.node(for: params)
                if let id { try node.endSession(vm: params.vm, id: id) }
                return try node.sessions(vm: params.vm)
            }.value
        } catch {
            self.error = error.localizedDescription
        }
    }
}
#endif
