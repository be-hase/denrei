import os
import RCAKit
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// The share extension (docs/spec/07-ios-app.md#share-extension): text, links and images
/// shared from another app, sent as an instruction to a session the user picks. It keeps
/// the instruction in its own group's share queue, with the images prepared there one at a
/// time; the app takes it from there on its next run, and sends it on its next channel to
/// that Mac. The extension can read nothing else of the app's: no keys, hosts or alerts.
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

/// Where an instruction goes: a session of one Mac.
struct ShareTarget: Hashable {
    var host: String
    var session: String
}

struct ShareView: View {
    let providers: [NSItemProvider]
    let done: () -> Void
    let cancel: () -> Void

    @State private var text = ""
    @State private var images: [SharedInstruction.SharedImage] = []
    @State private var loading = true
    @State private var loader: Task<Void, Never>?
    /// What was shared but isn't included, said before Send.
    @State private var left: [String] = []
    @State private var problem: String?
    @State private var sessions: SharedSessions?
    @State private var host: String?
    @State private var target: ShareTarget?
    @State private var saving = false

    private var hosts: [SharedSessions.Host] { sessions?.hosts ?? [] }
    private var choices: [SharedSessions.Session] {
        hosts.first { $0.id == host }?.sessions.filter(\.rc) ?? []
    }

    var body: some View {
        NavigationStack {
            Form {
                if sessions != nil, hosts.isEmpty {
                    Section {
                        Text("Open rca and connect to a Mac first: its sessions are listed here.")
                            .foregroundStyle(.secondary)
                    }
                } else if !hosts.isEmpty {
                    Section("Send to") {
                        if hosts.count > 1 {
                            Picker("Mac", selection: $host) {
                                ForEach(hosts, id: \.id) { Text(Self.name($0, among: hosts)).tag(Optional($0.id)) }
                            }
                        }
                        Picker("Session", selection: $target) {
                            Text("Choose…").tag(ShareTarget?.none)
                            if let host {
                                ForEach(choices, id: \.id) { s in
                                    Text(Self.name(s)).tag(Optional(ShareTarget(host: host, session: s.id)))
                                }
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
                if !left.isEmpty {
                    Section("Not included") {
                        ForEach(left, id: \.self) { Text($0).foregroundStyle(.orange) }
                    }
                }
                if let problem {
                    Section { Text(problem).foregroundStyle(.red) }
                }
            }
            .navigationTitle("Send to a Session")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel", action: cancelled).disabled(saving) }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Send") { Task { await send() } }
                        .disabled(loading || saving || target == nil
                                  || (text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && images.isEmpty))
                }
            }
        }
        .task {
            let task = Task { await load() }
            loader = task
            await task.value
        }
        .onChange(of: host) { _, host in
            if target?.host != host { target = nil }
        }
    }

    /// A Mac's name, with the start of its id when another one has the same name.
    static func name(_ host: SharedSessions.Host, among hosts: [SharedSessions.Host]) -> String {
        hosts.count(where: { $0.name == host.name }) > 1 ? "\(host.name) (\(host.id.prefix(6)))" : host.name
    }

    static func name(_ s: SharedSessions.Session) -> String {
        let agent = s.agent == "codex" ? "Codex" : "Claude"
        return s.label.map { "\($0) · \(agent)" } ?? "\(agent) · \(s.dir)"
    }

    /// Reads where to send to, then what was shared: text and links into the instruction,
    /// images prepared as the app prepares them and staged one at a time.
    private func load() async {
        defer { loading = false }
        sessions = await Task.detached { SharedFile<SharedSessions>(url: SharedPaths.destinations).read() }.value
            ?? SharedSessions(hosts: [], updated: 0)
        // The Mac and session used most recently first.
        let recent = hosts.max { ($0.sessions.map(\.active).max() ?? 0) < ($1.sessions.map(\.active).max() ?? 0) }
        host = recent?.id
        if let recent, let s = recent.sessions.filter(\.rc).max(by: { $0.active < $1.active }) {
            target = ShareTarget(host: recent.id, session: s.id)
        }
        let defaults = SharedPaths.shareDefaults
        let longEdge = defaults.object(forKey: "imageLongEdge") as? Int ?? ImagePreparation.defaultLongEdge
        let format = defaults.string(forKey: "imageFormat").flatMap(ImagePreparation.Format.init) ?? .automatic
        let queue = SharedPaths.shares
        var parts: [String] = []
        var unreadable = 0, tooLarge = 0, beyond = 0, overBudget = 0, textLost = 0
        var bytes = 0
        for provider in providers {
            if Task.isCancelled { break }
            if provider.hasItemConformingToTypeIdentifier(UTType.image.identifier) {
                guard images.count < AttachmentTransfer.maxPerMessage else {
                    beyond += 1
                    continue
                }
                switch await ShareLoading.stage(provider, into: queue, longEdge: longEdge, format: format) {
                case .staged(let image):
                    let size = image.bytes ?? 0
                    if bytes + size > ShareQueue.maxBytes {
                        queue.unstage([image])
                        overBudget += 1
                    } else {
                        bytes += size
                        images.append(image)
                    }
                case .tooLarge: tooLarge += 1
                case .unreadable, .timedOut: unreadable += 1
                case .cancelled: return
                }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
                if let url = await ShareLoading.text(provider, UTType.url) {
                    parts.append(url)
                } else {
                    textLost += 1
                }
            } else if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
                if let string = await ShareLoading.text(provider, UTType.plainText) {
                    parts.append(string)
                } else {
                    textLost += 1
                }
            }
        }
        text = parts.joined(separator: "\n")
        left = [
            unreadable > 0 ? String(localized: "^[\(unreadable) image](inflect: true) couldn't be read.") : nil,
            tooLarge > 0 ? String(localized: "^[\(tooLarge) image](inflect: true) too large, even made smaller.") : nil,
            beyond > 0 ? String(localized: "^[\(beyond) image](inflect: true) beyond six.") : nil,
            overBudget > 0 ? String(localized: "^[\(overBudget) image](inflect: true) beyond what one instruction takes.") : nil,
            textLost > 0 ? String(localized: "^[\(textLost) link or text](inflect: true) couldn't be read.") : nil,
        ].compactMap { $0 }
    }

    private func cancelled() {
        // Not while it is being kept: it is, or isn't, as Send says.
        guard !saving else { return }
        loader?.cancel()
        SharedPaths.shares.unstage(images)
        images = []
        cancel()
    }

    private func send() async {
        guard let target else { return }
        saving = true
        defer { saving = false }
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if images.isEmpty {
            // As the app will keep it: one that no channel takes is refused now.
            let command = Command(.promptSend(session: target.session, text: text))
            let entry = try? OutboxEntry(command: command, host: target.host, session: target.session, summary: OutboxEntry.sharedSummary)
            guard let entry, entry.json.count <= Channel.maxPlaintext else {
                problem = String(localized: "Too long to send.")
                return
            }
        }
        let images = images
        let result = await Task.detached { () -> String? in
            // Still a session of that Mac under remote control, as the app last saw them.
            let current = SharedFile<SharedSessions>(url: SharedPaths.destinations).read()
            guard current?.hosts.first(where: { $0.id == target.host })?.sessions
                .contains(where: { $0.id == target.session && $0.rc }) == true
            else { return String(localized: "That session isn't under remote control any more, or its Mac is gone. Choose again.") }
            do {
                try SharedPaths.shares.add(host: target.host, session: target.session, text: text, staged: images)
                return nil
            } catch {
                return String(localized: "Couldn't keep it for rca: \(String(describing: error))")
            }
        }.value
        if let result {
            problem = result
        } else {
            done()
        }
    }
}

/// Reading what was shared, off the main actor.
nonisolated enum ShareLoading {
    enum Staged: Sendable {
        case staged(SharedInstruction.SharedImage)
        case unreadable
        case tooLarge
        case timedOut
        case cancelled
    }

    /// How long one item may take to load and prepare.
    static let deadline: Duration = .seconds(20)

    /// Reads an image from its file (never whole into memory), prepares it and stages it in
    /// the queue; given up after `deadline`, or when the task is cancelled (the load is
    /// cancelled then, and not waited for).
    static func stage(
        _ provider: NSItemProvider, into queue: ShareQueue, longEdge: Int, format: ImagePreparation.Format
    ) async -> Staged {
        let once = Once<Staged>()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Staged, Never>) in
                once.start(continuation)
                let progress = provider.loadFileRepresentation(for: .image, openInPlace: false) { url, _, _ in
                    // The file is there only during this call.
                    let result: Staged
                    if let url {
                        do {
                            let prepared = try ImagePreparation.prepare(contentsOf: url, longEdge: longEdge, format: format)
                            result = .staged(try queue.stage(prepared))
                        } catch ImagePreparation.Failure.tooLarge {
                            result = .tooLarge
                        } catch {
                            result = .unreadable
                        }
                    } else {
                        result = .unreadable
                    }
                    // Too late: what was staged goes.
                    if !once.finish(result, loaded: true), case .staged(let image) = result { queue.unstage([image]) }
                }
                once.progress(progress)
                Task {
                    try? await Task.sleep(for: deadline)
                    once.finish(.timedOut)
                }
            }
        } onCancel: {
            once.finish(.cancelled)
        }
    }

    /// A text or link item as text; nil when it can't be read, or not within `deadline`
    /// (then it isn't waited for).
    static func text(_ provider: NSItemProvider, _ type: UTType) async -> String? {
        let once = Once<String?>()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<String?, Never>) in
                once.start(continuation)
                provider.loadItem(forTypeIdentifier: type.identifier, options: nil) { item, _ in
                    let text: String? = if let url = item as? URL {
                        url.absoluteString
                    } else if let string = item as? String {
                        string
                    } else if let data = item as? Data {
                        String(data: data, encoding: .utf8)
                    } else {
                        nil
                    }
                    once.finish(text, loaded: true)
                }
                Task {
                    try? await Task.sleep(for: deadline)
                    once.finish(nil)
                }
            }
        } onCancel: {
            once.finish(nil)
        }
    }

    /// Resumes a continuation once, and cancels the load when it isn't the load that ends
    /// it.
    final class Once<Value: Sendable>: @unchecked Sendable {
        private let lock = OSAllocatedUnfairLock()
        private var continuation: CheckedContinuation<Value, Never>?
        private var loading: Progress?
        private var finished = false
        /// How it ended, before there was a continuation (cancelled at once).
        private var early: Value?

        func start(_ continuation: CheckedContinuation<Value, Never>) {
            let early = lock.withLock { () -> Value?? in
                if !finished { self.continuation = continuation }
                return finished ? .some(self.early) : nil
            }
            if let early { continuation.resume(returning: early!) }
        }

        func progress(_ progress: Progress) {
            let cancel = lock.withLock { () -> Bool in
                if !finished { loading = progress }
                return finished
            }
            if cancel { progress.cancel() }
        }

        /// True if this ended it. The load is cancelled unless it is what ended (`loaded`).
        @discardableResult
        func finish(_ result: Value, loaded: Bool = false) -> Bool {
            let (ended, continuation, loading) = lock.withLock {
                () -> (Bool, CheckedContinuation<Value, Never>?, Progress?) in
                guard !finished else { return (false, nil, nil) }
                finished = true
                let waiting = self.continuation
                self.continuation = nil
                if waiting == nil { early = result }
                defer { self.loading = nil }
                return (true, waiting, self.loading)
            }
            guard ended else { return false }
            continuation?.resume(returning: result)
            if !loaded { loading?.cancel() }
            return true
        }
    }
}
