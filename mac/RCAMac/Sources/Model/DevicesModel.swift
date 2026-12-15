import Foundation
import Observation
import RCAControl

/// The devices window's list, from `devices.list`.
@Observable final class DevicesModel {
    private(set) var devices: [Device] = []
    private(set) var error: String?
    private(set) var loading = false
    /// Whether the window is open, so a restarted daemon refreshes it.
    var visible = false
    private let client: ControlClient

    init(client: ControlClient) {
        self.client = client
    }

    func refresh() async {
        await reload(clearingError: true)
    }

    /// The list again; an error of the change that came before stays shown.
    private func reload(clearingError: Bool) async {
        loading = true
        defer { loading = false }
        do {
            devices = try await client.devices()
            if clearingError { error = nil }
        } catch {
            self.error = error.localizedDescription
        }
    }

    func rename(_ device: Device, to name: String) async {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name != device.name else { return }
        do {
            try await client.renameDevice(id: device.id, to: name)
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
        await reload(clearingError: false)
    }

    func revoke(_ device: Device) async {
        do {
            try await client.revokeDevice(id: device.id)
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
        await reload(clearingError: false)
    }

    func daemonRestarted() {
        if visible { Task { await refresh() } }
    }
}
