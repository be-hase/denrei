import Foundation
import Synchronization

/// What the daemon reports while a pairing runs.
public enum PairEvent: Sendable, Equatable {
    /// The link to show as a QR code, valid for `expiresIn` seconds.
    case ticket(link: String, expiresIn: Int)
    /// A device to confirm after comparing the six words.
    case candidate(name: String, model: String, words: [String])
    /// The pairing ended: `detail` says by code what `message` does.
    case done(ok: Bool, message: String, detail: JSONValue? = nil)

    init?(_ v: JSONValue) {
        switch v["type"]?.stringValue {
        case "pair_ticket":
            guard let link = v["link"]?.stringValue else { return nil }
            self = .ticket(link: link, expiresIn: Int(v["expires_in"]?.intValue ?? 300))
        case "pair_candidate":
            self = .candidate(
                name: v["name"]?.stringValue ?? "",
                model: v["model"]?.stringValue ?? "",
                words: v["words"]?.arrayValue?.compactMap(\.stringValue) ?? [])
        case "pair_done":
            self = .done(
                ok: v["ok"]?.boolValue ?? false, message: v["message"]?.stringValue ?? "", detail: v["detail"])
        default:
            return nil
        }
    }
}

/// One pairing, over a connection that stays open until it ends: `{"type":"pair"}`, then
/// the daemon's ticket, candidate and outcome, and the user's `pair_confirm`. Ending the
/// connection cancels the ticket.
public final class PairingSession: Sendable {
    private let conn: ControlConnection
    /// The daemon's messages, until the outcome. Ends with an error if the connection
    /// drops first.
    public let events: AsyncThrowingStream<PairEvent, any Error>
    private let ended = Atomic<Bool>(false)

    init(path: String) throws(ControlError) {
        conn = try ControlConnection.connect(path: path)
        try conn.send(["type": "pair"], until: .now + Self.firstReply)
        let (events, continuation) = AsyncThrowingStream<PairEvent, any Error>.makeStream()
        self.events = events
        let conn = conn
        // Whoever stops listening ends the connection, which ends the pairing.
        continuation.onTermination = { @Sendable _ in conn.shutDown() }
        let thread = Thread {
            Self.read(conn, into: continuation)
        }
        thread.name = "denrei.pairing"
        thread.start()
    }

    deinit { conn.shutDown() }

    /// How long the daemon may take to open the ticket. After it, the wait has no limit:
    /// the daemon bounds the pairing itself and reports its end.
    static let firstReply: Duration = .seconds(10)

    /// The user's answer to a candidate.
    public func confirm(_ ok: Bool) {
        guard !ended.load(ordering: .relaxed) else { return }
        try? conn.send(["type": "pair_confirm", "ok": .bool(ok)])
    }

    /// Stops the pairing: the daemon drops the ticket, and a device that is pairing is
    /// turned away.
    public func cancel() {
        ended.store(true, ordering: .relaxed)
        conn.shutDown()
    }

    private static func read(
        _ conn: ControlConnection,
        into continuation: AsyncThrowingStream<PairEvent, any Error>.Continuation
    ) {
        do {
            var deadline: ContinuousClock.Instant? = .now + firstReply
            while true {
                guard let message = try conn.receive(until: deadline) else {
                    continuation.finish(throwing: ControlError.closed)
                    return
                }
                guard let event = PairEvent(message) else { continue }
                deadline = nil
                continuation.yield(event)
                if case .done = event {
                    continuation.finish()
                    conn.shutDown()
                    return
                }
            }
        } catch {
            continuation.finish(throwing: error)
        }
    }
}
