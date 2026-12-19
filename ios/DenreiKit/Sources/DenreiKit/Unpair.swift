import Foundation
import Network

/// Telling a Mac this device has already forgotten that it unpaired itself, on a channel
/// opened only for that, over the local path (docs/spec/06-security.md#unpairing): the device
/// handshake with the device key, `hello`, the `welcome`, then `{"t": "unpaired"}`, and the
/// Mac's `unpaired.ack`. The internet path isn't used: its offer goes to the Mac by push, and
/// where a push can reach the Mac, `unpaired` itself goes by push.
public enum UnpairChannel {
    public enum Outcome: Sendable, Equatable {
        /// The Mac took the `unpaired` and revoked the enrollment.
        case acknowledged
        /// The Mac no longer holds the enrollment: it said, in place of `welcome`, that it
        /// removed this device, or its `welcome` names another enrollment. Nothing was sent.
        case gone
    }

    /// How long the Mac has to answer `unpaired` (sending included).
    public static let answerWithin: Duration = .seconds(5)

    /// Unpairs this device from `host`, found on the local network with its discovery tags or
    /// at its last address (or at `endpoint`, when given). `still` is asked once the `welcome`
    /// is in, right before `unpaired` is sealed: false (the Mac was paired again here
    /// meanwhile, or the user stopped trying) sends nothing and throws `.closed`. Throws when
    /// the Mac can't be reached, refuses in cleartext, or doesn't answer in time: none of
    /// those settles anything. A host held without an enrollment isn't tried: nothing would
    /// tell its pairing from a later one.
    public static func send(
        to host: PairedHost, keys: DeviceKeys, app: Hello.App, at endpoint: NWEndpoint? = nil,
        browsing timeout: Duration = ChannelSession.browseTimeout,
        still: @escaping @Sendable () async -> Bool = { true }
    ) async throws(ConnectionError) -> Outcome {
        guard let enrollment = host.enrollment else { throw .unexpected("no enrollment held for the Mac") }
        let hello = Hello(app: app)
        let connected: ChannelSession.Connected
        do throws(ConnectionError) {
            connected = if let endpoint {
                try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
            } else {
                try await ChannelSession.connect(to: host, keys: keys, hello: hello, browsing: timeout)
            }
        } catch .unpaired {
            // Said on the channel, with the host key: the device's latest enrollment there is
            // revoked, so the Mac holds none of it.
            return .gone
        }
        return try await send(on: connected, enrollment: enrollment, still: still)
    }

    /// Sends `unpaired` on a channel just opened up to its `welcome`, and waits for the
    /// acknowledgement of `enrollment`. The channel is closed afterwards.
    static func send(
        on connected: ChannelSession.Connected, enrollment held: Int64, still: @escaping @Sendable () async -> Bool
    ) async throws(ConnectionError) -> Outcome {
        let session = connected.session
        defer { Task { await session.close() } }
        // The welcome names the Mac's current enrollment for this device: another one than
        // the one forgotten is a later pairing, which isn't this one's to end. One that names
        // none can't be told from it.
        guard case .welcome(let w)? = try? ServerMessage(json: connected.welcome), let current = w.host.enrollment else {
            throw .unexpected("the welcome names no enrollment")
        }
        guard current == held else { return .gone }
        return try await withDeadline(answerWithin, "the Mac's unpaired.ack", onTimeout: { reason in
            Task { await session.end(reason) }
        }) { () async throws(ConnectionError) -> Outcome in
            // Asked again once it can go, so a stop that came meanwhile still holds.
            guard try await session.send(json: Data(#"{"t":"unpaired"}"#.utf8), if: still) else { throw .closed }
            var messages = session.messages.makeAsyncIterator()
            // What the welcome starts (events, caught_up) goes by.
            while let data = try await messages.next() {
                guard case .unpairedAck(let enrollment)? = try? ServerMessage(json: data), enrollment == held
                else { continue }
                return .acknowledged
            }
            throw await session.closeReason ?? .closed
        }
    }
}
