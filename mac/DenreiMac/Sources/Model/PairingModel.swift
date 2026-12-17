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
        /// The answer went to the daemon; its outcome follows.
        case answered(confirmed: Bool)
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
        case .connecting, .waiting, .compare, .answered: true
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
            step = .compare(link: link ?? "", name: name, model: model, words: words)
        case .done(let ok, let message):
            step = .done(ok: ok, message: DaemonText.shown(message))
        }
    }

    private var link: String? {
        switch step {
        case .waiting(let link, _), .compare(let link, _, _, _): link
        default: nil
        }
    }

    /// The user's answer after comparing the words.
    func answer(_ confirmed: Bool) {
        guard case .compare = step, let session else { return }
        session.confirm(confirmed)
        step = .answered(confirmed: confirmed)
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
