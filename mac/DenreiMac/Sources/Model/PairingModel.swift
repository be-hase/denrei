import DenreiControl
import Foundation
import Observation

/// The pairing window's state, driven by the daemon's `pair` request.
@Observable final class PairingModel {
    enum Step: Equatable {
        case idle
        case connecting
        /// The QR code is up; no device yet.
        case waiting(link: String, expires: Date)
        /// A device to confirm.
        case compare(link: String, name: String, model: String, words: [String])
        /// Confirmed here; the device has yet to confirm, and this Mac may still cancel.
        case confirmed(name: String, model: String)
        /// The cancel went to the daemon; its outcome follows.
        case cancelling
        case done(ok: Bool, message: String)
        case failed(String)
    }

    private(set) var step: Step = .idle
    private let client: ControlClient
    private var session: PairingSession?
    private var task: Task<Void, Never>?
    private var attempt = 0

    init(client: ControlClient) {
        self.client = client
    }

    var isRunning: Bool {
        switch step {
        case .connecting, .waiting, .compare, .confirmed, .cancelling: true
        default: false
        }
    }

    #if DEBUG
    private var fixed = false

    /// Shows this step, and asks no daemon (Demo.swift).
    func demo(_ step: Step) {
        self.step = step
        fixed = true
    }
    #endif

    func start() {
        #if DEBUG
        if fixed { return }
        #endif
        cancel()
        attempt += 1
        let current = attempt
        step = .connecting
        task = Task {
            do {
                let s = try await client.pair()
                guard current == attempt else {
                    s.cancel()
                    return
                }
                session = s
                for try await event in s.events {
                    guard current == attempt else { return }
                    handle(event)
                }
            } catch {
                guard current == attempt else { return }
                if case .done = step { return }
                step = .failed(Self.describe(error))
            }
            if current == attempt { session = nil }
        }
    }

    private func handle(_ event: PairEvent) {
        switch event {
        case .ticket(let link, let expiresIn):
            step = .waiting(link: link, expires: .now.addingTimeInterval(TimeInterval(expiresIn)))
        case .candidate(let name, let model, let words):
            candidate = model
            step = .compare(link: link ?? "", name: name, model: model, words: words)
        case .done(let ok, let message, let detail):
            step = .done(ok: ok, message: Self.shown(message, detail: detail, model: candidate))
        }
    }

    /// The model of the device being paired, as it gave it ("iPhone18,1").
    private var candidate = ""

    /// What kind of device a model names, for the words that wait for it.
    enum DeviceKind {
        case iPhone, iPad, other

        init(model: String) {
            if model.hasPrefix("iPhone") {
                self = .iPhone
            } else if model.hasPrefix("iPad") {
                self = .iPad
            } else {
                self = .other
            }
        }
    }

    /// How the pairing ended, naming the kind of device where the daemon says "the device".
    static func shown(_ message: String, detail: JSONValue?, model: String) -> String {
        guard detail?["code"]?.stringValue == "cancelled_on_device" else { return DaemonText.shown(message, detail: detail) }
        switch DeviceKind(model: model) {
        case .iPhone: return String(localized: "Cancelled on the iPhone.")
        case .iPad: return String(localized: "Cancelled on the iPad.")
        case .other: return String(localized: "Cancelled on the device.")
        }
    }

    private var link: String? {
        switch step {
        case .waiting(let link, _), .compare(let link, _, _, _): link
        default: nil
        }
    }

    /// The user's answer after comparing the words. A confirmation waits for the device's,
    /// and may still be taken back by a cancel until then.
    func answer(_ confirmed: Bool) {
        guard let session else { return }
        switch step {
        case .compare(_, let name, let model, _):
            session.confirm(confirmed)
            step = confirmed ? .confirmed(name: name, model: model) : .cancelling
        case .confirmed where !confirmed:
            session.confirm(false)
            step = .cancelling
        default:
            return
        }
    }

    /// Ends the pairing; the daemon drops the ticket.
    func cancel() {
        attempt += 1
        task?.cancel()
        task = nil
        session?.cancel()
        session = nil
        step = .idle
    }

    private static func describe(_ error: any Error) -> String {
        switch error as? ControlError {
        case .closed?:
            String(localized: "The daemon ended the pairing.")
        case let e?:
            e.localizedDescription
        case nil:
            error.localizedDescription
        }
    }
}
