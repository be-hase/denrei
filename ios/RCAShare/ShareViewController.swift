import RCAKit
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// The share extension (docs/spec/07-ios-app.md#targets): text, links and images shared from
/// another app, sent as an instruction to a session the user picks. Text goes into the
/// device outbox; with images (which go only over a channel) it waits in the share queue.
/// The app sends either on its next channel to that Mac.
final class ShareViewController: UIViewController {
    override func viewDidLoad() {
        super.viewDidLoad()
        let items = (extensionContext?.inputItems as? [NSExtensionItem]) ?? []
        let providers = items.flatMap { $0.attachments ?? [] }
        let view = ShareView(providers: providers) { [weak self] in
            self?.extensionContext?.completeRequest(returningItems: nil)
        } cancel: { [weak self] in
            self?.extensionContext?.cancelRequest(withError: CocoaError(.userCancelled))
        }
        let host = UIHostingController(rootView: view)
        addChild(host)
        host.view.frame = self.view.bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        self.view.addSubview(host.view)
        host.didMove(toParent: self)
    }
}

struct ShareView: View {
    let providers: [NSItemProvider]
    let done: () -> Void
    let cancel: () -> Void

    @State private var text = ""
    @State private var images: [PreparedImage] = []
    @State private var loading = true
    @State private var problem: String?
    @State private var sessions = SharedFile<SharedSessions>(url: SharedPaths.sessions).read()
    @State private var host: String?
    @State private var session: String?
    @State private var saving = false

    private var hosts: [SharedSessions.Host] { sessions?.hosts ?? [] }
    private var choices: [SharedSessions.Session] {
        hosts.first { $0.id == host }?.sessions.filter(\.rc) ?? []
    }

    var body: some View {
        NavigationStack {
            Form {
                if hosts.isEmpty {
                    Section {
                        Text("Open rca and connect to a Mac first: its sessions are listed here.")
                            .foregroundStyle(.secondary)
                    }
                } else {
                    Section("Send to") {
                        if hosts.count > 1 {
                            Picker("Mac", selection: $host) {
                                ForEach(hosts, id: \.id) { Text($0.name).tag(Optional($0.id)) }
                            }
                        }
                        Picker("Session", selection: $session) {
                            Text("Choose…").tag(String?.none)
                            ForEach(choices, id: \.id) { s in
                                Text(Self.name(s)).tag(Optional(s.id))
                            }
                        }
                        if choices.isEmpty {
                            Text("No session of this Mac is under remote control.").font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
                Section {
                    TextField("Instruction", text: $text, axis: .vertical).lineLimit(3...10)
                    if loading {
                        ProgressView()
                    } else if !images.isEmpty {
                        Label("^[\(images.count) image](inflect: true)", systemImage: "photo")
                    }
                } footer: {
                    Text(images.isEmpty
                         ? "Sent when rca next connects to the Mac. If that is more than 10 minutes away, it waits in rca's list as not sent, to send again or discard."
                         : "Sent with its images when rca next connects to the Mac over its own connection, within 10 minutes. Later than that, it isn't sent, and rca says so.")
                }
                if let problem {
                    Section { Text(problem).foregroundStyle(.red) }
                }
            }
            .navigationTitle("Send to a Session")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel", action: cancel) }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Send") { send() }
                        .disabled(loading || saving || session == nil
                                  || (text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && images.isEmpty))
                }
            }
        }
        .task { await load() }
        .onChange(of: host) { _, _ in
            if !choices.contains(where: { $0.id == session }) { session = nil }
        }
    }

    static func name(_ s: SharedSessions.Session) -> String {
        let agent = s.agent == "codex" ? "Codex" : "Claude"
        return s.label.map { "\($0) · \(agent)" } ?? "\(agent) · \(s.dir)"
    }

    /// Reads what was shared: text and links into the instruction, images prepared as the
    /// app prepares them.
    private func load() async {
        defer { loading = false }
        // The Mac and session used most recently first.
        let recent = hosts.max { ($0.sessions.map(\.active).max() ?? 0) < ($1.sessions.map(\.active).max() ?? 0) }
        host = recent?.id
        session = recent?.sessions.filter(\.rc).max { $0.active < $1.active }?.id
        let defaults = SharedPaths.defaults
        let longEdge = defaults.object(forKey: "imageLongEdge") as? Int ?? ImagePreparation.defaultLongEdge
        let format = defaults.string(forKey: "imageFormat").flatMap(ImagePreparation.Format.init) ?? .automatic
        var parts: [String] = []
        var unreadable = 0
        for provider in providers {
            if provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) {
                guard images.count < AttachmentTransfer.maxPerMessage else { continue }
                guard let data = await Self.data(provider, UTType.image) else {
                    unreadable += 1
                    continue
                }
                let prepared = await Task.detached(priority: .userInitiated) {
                    try? ImagePreparation.prepare(data, longEdge: longEdge, format: format)
                }.value
                if let prepared { images.append(prepared) } else { unreadable += 1 }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier),
                      let url = try? await provider.loadItem(forTypeIdentifier: UTType.url.identifier) as? URL {
                parts.append(url.absoluteString)
            } else if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier),
                      let string = try? await provider.loadItem(forTypeIdentifier: UTType.plainText.identifier) as? String {
                parts.append(string)
            }
        }
        text = parts.joined(separator: "\n")
        if unreadable > 0 { problem = String(localized: "^[\(unreadable) image](inflect: true) couldn't be read or is too large.") }
    }

    private static func data(_ provider: NSItemProvider, _ type: UTType) async -> Data? {
        await withCheckedContinuation { continuation in
            _ = provider.loadDataRepresentation(for: type) { data, _ in continuation.resume(returning: data) }
        }
    }

    private func send() {
        guard let host, let session else { return }
        saving = true
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            if images.isEmpty {
                let command = Command(.promptSend(session: session, text: text))
                let entry = try OutboxEntry(command: command, host: host, session: session, summary: OutboxEntry.sharedSummary)
                guard entry.json.count <= Channel.maxPlaintext else {
                    problem = String(localized: "Too long to send.")
                    saving = false
                    return
                }
                try Outbox(url: SharedPaths.outbox).add(entry)
            } else {
                try SharedPaths.shares.add(host: host, session: session, text: text, images: images)
            }
            SharedPaths.log("share: kept for \(session.suffix(6))")
            done()
        } catch {
            problem = String(localized: "Couldn't keep it for rca: \(String(describing: error))")
            saving = false
        }
    }
}
