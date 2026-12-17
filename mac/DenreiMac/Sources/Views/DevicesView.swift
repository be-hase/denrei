import DenreiControl
import SwiftUI

/// The paired devices, with Rename and Revoke.
struct DevicesView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.openWindow) private var openWindow

    @State private var selection: Device.ID?
    @State private var renaming: Device?
    @State private var newName = ""
    @State private var revoking: Device?

    private var model: DevicesModel { app.devices }

    private var selected: Device? {
        model.devices.first { $0.id == selection }
    }

    var body: some View {
        VStack(spacing: 0) {
            Table(model.devices, selection: $selection) {
                TableColumn("Name") { Text(PairingView.printable($0.name)) }
                TableColumn("Model") { Text(PairingView.printable($0.model)) }
                TableColumn("Added") { d in
                    Text(d.addedAt?.formatted(date: .abbreviated, time: .shortened) ?? "—")
                }
                .width(min: 120, ideal: 170)
                TableColumn("Last Seen") { d in
                    if let seen = d.lastSeenAt {
                        Text(seen, format: .relative(presentation: .named))
                    } else {
                        Text("Never connected").foregroundStyle(.secondary)
                    }
                }
            }
            .contextMenu(forSelectionType: Device.ID.self) { ids in
                if let d = model.devices.first(where: { ids.contains($0.id) }) {
                    Button("Rename…") { startRename(d) }
                    Button("Revoke…", role: .destructive) { revoking = d }
                }
            }
            .overlay {
                if model.devices.isEmpty, !model.loading {
                    ContentUnavailableView {
                        Label("No Paired Devices", systemImage: "iphone")
                    } description: {
                        Text("Pair your iPhone or iPad to control your sessions from it.")
                    } actions: {
                        Button("Pair a Device…") {
                            openWindow(id: WindowID.pair)
                        }
                    }
                }
            }
            Divider()
            HStack {
                if let error = model.error {
                    Label(error, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
                Spacer()
                Button("Rename…") { selected.map(startRename) }
                    .disabled(selected == nil)
                Button("Revoke…") { revoking = selected }
                    .disabled(selected == nil)
            }
            .padding(10)
        }
        .frame(minWidth: 480, minHeight: 240)
        .toolbar {
            Button {
                Task { await model.refresh() }
            } label: {
                Label("Refresh", systemImage: "arrow.clockwise")
            }
        }
        .task {
            model.visible = true
            await model.refresh()
        }
        .onDisappear { model.visible = false }
        .sheet(item: $renaming) { device in
            RenameSheet(device: device, name: $newName) { name in
                Task { await model.rename(device, to: name) }
            }
        }
        .confirmationDialog(
            "Revoke \(PairingView.printable(revoking?.name ?? ""))?",
            isPresented: Binding(get: { revoking != nil }, set: { if !$0 { revoking = nil } }),
            presenting: revoking
        ) { device in
            Button("Revoke", role: .destructive) {
                Task { await model.revoke(device) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("It is disconnected at once and can't connect again. To use it again, pair it again.")
        }
    }

    private func startRename(_ d: Device) {
        newName = d.name
        renaming = d
    }
}

private struct RenameSheet: View {
    let device: Device
    @Binding var name: String
    let rename: (String) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Rename \(PairingView.printable(device.name))")
                .font(.headline)
            TextField("Name", text: $name)
                .textFieldStyle(.roundedBorder)
                .frame(width: 280)
                .onSubmit(submit)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Rename", action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(name.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .padding(20)
    }

    private func submit() {
        rename(name)
        dismiss()
    }
}
