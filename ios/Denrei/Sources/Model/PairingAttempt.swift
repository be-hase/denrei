import DenreiKit
import Foundation

/// One pairing with the Mac of a link, from its start until it is done, or failed
/// (docs/spec/06-security.md#pairing). The device core runs it, and says how it goes.
@MainActor
final class PairingAttempt {
    /// The six fingerprint words, the same as those shown at the Mac, once it shows them.
    private(set) var words: [String] = []
    /// The Mac's name, as it gives it with the words.
    private(set) var hostName = ""
    let link: String
    /// The Mac's id, which its link pins.
    let host: String
    /// Given up while it connected, and not by the user: a link that is still good goes back.
    private(set) var givesLinkBack = false

    private let device: any DeviceCalls
    private let number: Int64
    private var givenUp = false
    private var shown: Result<Void, ConnectionFailed>?
    private var ended: Result<PairedHost, ConnectionFailed>?
    private var waiting: [CheckedContinuation<Void, Never>] = []

    init(link: String, host: String, number: Int64, device: any DeviceCalls) {
        self.link = link
        self.host = host
        self.number = number
        self.device = device
    }

    /// Waits until the Mac shows the words too.
    func compared() async throws(ConnectionFailed) {
        while shown == nil { await change() }
        try shown?.get()
    }

    /// The Mac, once both sides confirmed.
    func outcome() async throws(ConnectionFailed) -> PairedHost {
        while true {
            if let ended { return try ended.get() }
            await change()
        }
    }

    /// Words match: the Mac is told, and pairs once its user says so too (they may have already).
    func confirm() { answer(true) }

    /// The Mac is told. One that its confirmation paired meanwhile is unpaired again.
    /// `givingLinkBack`: the user didn't give it up.
    func giveUp(givingLinkBack: Bool = false) {
        guard !givenUp, ended == nil else { return }
        givenUp = true
        givesLinkBack = givingLinkBack
        answer(false)
        end(.failure(.closed))
    }

    private func answer(_ matches: Bool) { device.call("answer_pairing", ["pairing": number, "matches": matches]) }

    /// What the core says of it. False: it was given up here.
    func heard(_ kind: String, _ said: [String: JSONValue]) -> Bool {
        guard !givenUp else { return false }
        switch kind {
        case "pair.words":
            if case .array(let list)? = said["words"] {
                words = list.compactMap { if case .string(let word) = $0 { word } else { nil } }
            }
            if case .string(let name)? = said["name"] { hostName = name }
            shown = .success(())
            changed()
        case "pair.done":
            end(said["host"].flatMap(PairedHost.init).map(Result.success) ?? .failure(.disconnected))
        case "pair.failed": end(.failure(said["error"].map(ConnectionFailed.init) ?? .disconnected))
        case "pair.given_up": end(.failure(.closed))
        default: break
        }
        return true
    }

    private func end(_ how: Result<PairedHost, ConnectionFailed>) {
        ended = how
        if shown == nil, case .failure(let why) = how { shown = .failure(why) }
        changed()
    }

    private func change() async { await withCheckedContinuation { waiting.append($0) } }

    private func changed() {
        let waiting = waiting
        self.waiting = []
        for waiter in waiting { waiter.resume() }
    }
}
