import HorcruxConsoleKit
import SwiftUI

struct ConnectView: View {
    @EnvironmentObject var model: AppModel
    @FocusState private var focus: Field?
    enum Field { case node, user, password, code }

    var body: some View {
        Form {
            Section {
                TextField("Node (host or https://host:port)", text: $model.node)
                    .textContentType(.URL)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($focus, equals: .node)
                    .accessibilityIdentifier("connect-node")
                TextField("User", text: $model.user)
                    .textContentType(.username)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($focus, equals: .user)
                    .accessibilityIdentifier("connect-user")
                SecureField("Password", text: $model.password)
                    .textContentType(.password)
                    .focused($focus, equals: .password)
                    .submitLabel(.go)
                    .onSubmit { Task { await model.connect() } }
                    .accessibilityIdentifier("connect-password")
            } header: {
                Text("Sign in to a Horcrux node")
            } footer: {
                Text("The app talks only to the node you enter, over HTTPS. A node with its own certificate is trusted once you confirm its fingerprint.")
            }
            if model.tfaChallenge != nil {
                Section("Second factor") {
                    TextField("Authenticator or recovery code", text: $model.tfaCode)
                        .textContentType(.oneTimeCode)
                        .keyboardType(.asciiCapable)
                        .textInputAutocapitalization(.never)
                        .focused($focus, equals: .code)
                        .accessibilityIdentifier("connect-tfa")
                    Button("Verify") { Task { await model.submitSecondFactor() } }
                        .disabled(model.tfaCode.isEmpty || model.busy)
                }
            }
            Section {
                Button {
                    focus = nil
                    Task { await model.connect() }
                } label: {
                    HStack {
                        Text("Connect")
                        Spacer()
                        if model.busy { ProgressView() }
                    }
                }
                .disabled(model.node.isEmpty || model.user.isEmpty || model.password.isEmpty || model.busy)
                .accessibilityIdentifier("connect-go")
            }
            if let e = model.error {
                Section {
                    Text(e).foregroundStyle(.red).accessibilityIdentifier("connect-error")
                }
            }
            if model.saved.count > 1 {
                Section("Recent nodes") {
                    ForEach(model.saved, id: \.node) { s in
                        Button {
                            model.node = s.node
                            model.user = s.user
                            focus = .password
                        } label: {
                            VStack(alignment: .leading) {
                                Text(s.node)
                                Text(s.user).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                    }
                }
            }
        }
        .navigationTitle("Horcrux Console")
        .overlay(alignment: .bottomLeading) {
            if !model.trace.isEmpty {
                // QA runs only (AppModel.step): invisible, read by the UI tests
                Text(" ").frame(width: 1, height: 1).opacity(0.01)
                    .accessibilityLabel(model.trace).accessibilityIdentifier("connect-trace")
            }
        }
    }
}

struct VmListView: View {
    @EnvironmentObject var model: AppModel
    @State private var viewOnly = false
    #if canImport(HorcruxClientCore)
    @State private var sessionsVM: VmSummary?
    #endif

    var body: some View {
        List {
            if model.vms.isEmpty {
                Text("No VMs you can open on this node.").foregroundStyle(.secondary)
            }
            Toggle("Connect view only", isOn: $viewOnly)
                .accessibilityIdentifier("connect-view-only")
            ForEach(model.vms) { vm in
                NavigationLink(value: Route.console(vm, viewOnly: viewOnly)) {
                    HStack {
                        Image(systemName: vm.running ? "play.circle.fill" : "stop.circle")
                            .foregroundStyle(vm.running ? .green : .secondary)
                        VStack(alignment: .leading) {
                            Text(vm.name)
                            Text(vm.status + (vm.cpus.map { " \u{00b7} \($0) vCPU" } ?? "") + (vm.memory.map { " \u{00b7} \($0) MB" } ?? ""))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
                .disabled(!vm.running)
                .accessibilityIdentifier("vm-\(vm.id)")
                #if canImport(HorcruxClientCore)
                Button("Sessions for \(vm.name)") { sessionsVM = vm }
                    .accessibilityIdentifier("sessions-\(vm.id)")
                #endif
            }
        }
        #if canImport(HorcruxClientCore)
        .sheet(item: $sessionsVM) { vm in
            if let target = model.target(for: vm) { SessionsView(target: target, title: vm.name) }
        }
        #endif
        .refreshable { await model.refreshVms() }
        .navigationTitle(model.client?.base.host ?? "VMs")
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button("Sign out") { model.signOut() }
            }
        }
    }
}
