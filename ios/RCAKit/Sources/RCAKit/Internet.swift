import CryptoKit
import Foundation
import Synchronization

// The device's side of the internet path (docs/spec/04-transport.md#signaling): an `rca-rtc`
// attempt, an `rtc.offer` (or `pair.offer`) sealed to the host and pushed through the
// gateway, the answer from a sealed push, and the channel on the data channel once it opens.

/// What an internet attempt needs from `rca-rtc`, so that tests can stand in for it.
protocol InternetAttempt: FrameTransport {
    /// The attempt's own `ice`, once gathering has ended.
    func gathered() async throws(ConnectionError) -> Ice
    /// Applies the host's `ice`; the channel must open within `openWithin`.
    func apply(remote ice: Ice, openWithin: Duration) throws(ConnectionError)
    /// Waits for the data channel to open; returns the selected candidate pair.
    func opened() async throws(ConnectionError) -> String
}

/// Starts internet attempts as the device.
protocol InternetRtc: Sendable {
    func beginAttempt(openWithin: Duration) throws(ConnectionError) -> any InternetAttempt
}

extension RtcAttempt: InternetAttempt {}

extension RtcInstance: InternetRtc {
    func beginAttempt(openWithin: Duration) throws(ConnectionError) -> any InternetAttempt {
        try begin(role: .device, openWithin: openWithin)
    }
}

/// Which path a channel runs on.
public enum ChannelPath: Sendable, Equatable {
    /// The local network (TCP).
    case local
    /// The internet path (a WebRTC data channel), with the selected candidate pair.
    case internet(String)
}

/// How far an internet attempt has got, for what the app shows meanwhile.
public enum InternetProgress: Sendable, Equatable {
    /// The offer went out.
    case offered
    /// No answer yet after `InternetTiming.noAnswer`: the Mac may not be running or awake, or
    /// a push was delayed. The attempt goes on, and a late answer is still used.
    case noAnswerYet
    /// The Mac answered; the two sides are connecting.
    case answered
}

/// The internet path's timers (docs/spec/04-transport.md#signaling).
public struct InternetTiming: Sendable {
    /// An attempt's lifetime: the offer's `expires`, and the attempt's `open_by`.
    public var expiry: Duration = .seconds(60)
    /// After the answer, the channel must open within this, or the network can't connect
    /// directly.
    public var afterAnswer: Duration = .seconds(10)
    /// An answer with less time than this left isn't applied: a new attempt starts.
    public var minimumLeft: Duration = .seconds(3)
    /// Without an answer this long, the app says the Mac didn't answer, and the offer goes
    /// again.
    public var noAnswer: Duration = .seconds(15)
    /// The wait before the next repeat of the offer, doubling each time.
    public var resend: Duration = .seconds(10)

    public init() {}
}

/// The answer to an attempt, or its rejection, from a sealed push the pinned host signed.
enum AttemptReply: Sendable, Equatable {
    case answer(Ice)
    case reject(String)
}

/// The device's pending internet attempts, keyed by host and attempt id: answers from sealed
/// pushes reach their attempt here (docs/spec/04-transport.md#signaling, "Attempt binding").
public final class InternetAnswers: Sendable {
    public enum Mode: String, Sendable {
        case device
        case pairing
    }

    /// The device keeps at most this many attempts open.
    public static let maxOpen = 8

    struct Key: Hashable {
        let host: KeyID
        let attempt: Data
    }

    private struct Entry {
        let mode: Mode
        /// The host's key, pinned (during pairing, the key from the QR code).
        let hostKey: P256.Signing.PublicKey
        let events: Inbox<AttemptEvent>
    }

    private let entries = Mutex<[Key: Entry]>([:])

    public init() {}

    /// Registers a pending attempt.
    func open(host: P256.Signing.PublicKey, mode: Mode, attempt: Data) throws(ConnectionError) -> Inbox<AttemptEvent> {
        let events = Inbox<AttemptEvent>()
        let key = Key(host: KeyID(publicKey: host), attempt: attempt)
        let added = entries.withLock { e in
            guard e.count < Self.maxOpen, e[key] == nil else { return false }
            e[key] = Entry(mode: mode, hostKey: host, events: events)
            return true
        }
        guard added else { throw .network("too many internet attempts at once") }
        return events
    }

    func close(host: KeyID, attempt: Data) {
        entries.withLock { _ = $0.removeValue(forKey: Key(host: host, attempt: attempt)) }
    }

    /// The pinned key of a host this device is pairing with over the internet, if it has a
    /// pending attempt: the key to open that host's pushes with.
    public func pairingKey(for host: String) -> P256.Signing.PublicKey? {
        entries.withLock { e in
            e.first { $0.key.host.text == host && $0.value.mode == .pairing }?.value.hostKey
        }
    }

    /// Hands an `rtc.answer` or `rtc.reject` to its attempt. `host` is the host whose pinned
    /// key opened the push. Anything else, or a message for an attempt this device doesn't
    /// have pending with that host, is dropped: false then.
    @discardableResult
    public func deliver(_ signal: Signal, from host: KeyID) -> Bool {
        let (attempt, reply): (Data, AttemptReply)
        switch signal {
        case .rtcAnswer(let a, let ice): (attempt, reply) = (a, .answer(ice))
        case .rtcReject(let a, let code): (attempt, reply) = (a, .reject(code))
        default: return false
        }
        guard let entry = entries.withLock({ $0[Key(host: host, attempt: attempt)] }) else { return false }
        entry.events.append(.reply(reply))
        return true
    }

    var count: Int { entries.withLock { $0.count } }
}

/// What an attempt waits for: a reply, or the time to look at its timers.
enum AttemptEvent: Sendable, Equatable {
    case reply(AttemptReply)
    case tick
}

/// The internet path of one device: its `rca-rtc` instance (started at the first attempt),
/// the pending attempts, and the gateway the offers go through.
public final class InternetPath: Sendable {
    /// Sends a push request through the gateway.
    public typealias Post = @Sendable (PushBody) async throws(GatewayError) -> Void

    public let answers = InternetAnswers()
    let timing: InternetTiming
    private let post: Post
    private let config: Mutex<RtcInstance.Config>
    private let instance = Mutex<(any InternetRtc)?>(nil)

    /// `config` sets up the `rca-rtc` instance; the interfaces follow `setInterfaces`.
    public init(config: RtcInstance.Config = RtcInstance.Config(), timing: InternetTiming = InternetTiming(), post: @escaping Post) {
        self.config = Mutex(config)
        self.timing = timing
        self.post = post
    }

    /// With a stand-in for `rca-rtc`, for tests.
    init(rtc: any InternetRtc, timing: InternetTiming, post: @escaping Post) {
        config = Mutex(RtcInstance.Config())
        instance.withLock { $0 = rtc }
        self.timing = timing
        self.post = post
    }

    /// The interface names to use, the one in use first, as `NWPathMonitor` reports them.
    public func setInterfaces(_ names: [String]) {
        config.withLock { $0.interfaces = names }
        if let rtc = instance.withLock({ $0 }) as? RtcInstance { rtc.setInterfaces(names) }
    }

    private func rtc() throws(ConnectionError) -> any InternetRtc {
        let config = config.withLock { $0 }
        return try instance.withLock { (i: inout (any InternetRtc)?) throws(ConnectionError) -> any InternetRtc in
            if let i { return i }
            let made = try RtcInstance(config: config)
            i = made
            return made
        }
    }

    /// Begins an attempt; an instance that stopped (after a panic) is replaced once.
    private func begin() throws(ConnectionError) -> any InternetAttempt {
        do throws(ConnectionError) {
            return try rtc().beginAttempt(openWithin: timing.expiry)
        } catch {
            instance.withLock { i in if i is RtcInstance { i = nil } }
            return try rtc().beginAttempt(openWithin: timing.expiry)
        }
    }

    // MARK: Device mode

    /// Connects to a paired host over the internet path as this device: an `rtc.offer`
    /// through the gateway, then the channel handshake, `hello` and `welcome` on the data
    /// channel. `reply` is this device's push address for the host, when the host may not
    /// have it yet. Throws `.noAnswer` when the Mac doesn't answer within the attempt's
    /// lifetime, and `.noDirectPath` when it answered but the channel didn't open.
    public func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, reply: Signed? = nil,
        progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> ChannelSession.Connected {
        guard host.usableHostPush(device: keys.signer.publicKey) != nil else {
            throw .unexpected("the Mac hasn't given this device a push address yet")
        }
        while true {
            let outcome = try await attempt(hostKey: host.key, mode: .device, progress: progress) {
                attempt, ice, expires throws(ConnectionError) -> PushBody in
                let message = SignalMessage.rtcOffer(attempt: attempt, ice: ice, expires: expires, reply: reply)
                do throws(SealedPush.Failure) {
                    return try SealedPush.toHost(message, host: host, keys: keys, urgent: true)
                } catch .tooLarge {
                    throw .channel(.tooLarge)
                } catch {
                    throw .unexpected(error.description)
                }
            } then: { transport, path throws(ConnectionError) in
                try await ChannelSession.connect(to: host, keys: keys, hello: hello, over: transport, path: .internet(path))
            }
            if case .done(let connected) = outcome { return connected }
        }
    }

    // MARK: Pairing

    /// Pairs over the internet path: a `pair.offer` with the link's pairing address, then the
    /// pairing handshake and request on the data channel. `reply` is this device's push
    /// address for the host (`ios`), where the answer goes. The ticket allows one attempt: if
    /// it fails, pairing needs a new link.
    public func pair(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String, reply: Signed,
        push: [String: Signed] = [:], progress: Pairing.Progress? = nil,
        attempts: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> Pairing {
        guard link.pairingAddress != nil else { throw .unexpected("this pairing link has no pairing address") }
        let outcome = try await attempt(hostKey: link.hostKey, mode: .pairing, progress: attempts) {
            attempt, ice, expires throws(ConnectionError) -> PushBody in
            let message: Data
            do throws(RCAError) {
                message = try SignalMessage.pairOffer(
                    attempt: attempt, ice: ice, expires: expires, reply: reply, link: link, keys: keys)
            } catch {
                throw .channel(error)
            }
            do throws(SealedPush.Failure) {
                return try SealedPush.toPairing(message, link: link, keys: keys)
            } catch .tooLarge {
                throw .channel(.tooLarge)
            } catch {
                throw .unexpected(error.description)
            }
        } then: { transport, _ throws(ConnectionError) in
            try await Pairing.start(link, keys: keys, name: name, model: model, over: transport, push: push, progress: progress)
        }
        guard case .done(let pairing) = outcome else {
            // A new attempt would need a new ticket.
            throw .noAnswer
        }
        return pairing
    }

    // MARK: One attempt

    enum Outcome<T: Sendable>: Sendable {
        case done(T)
        /// The answer came too late to apply: the attempt closed, and a new one may start.
        case again
    }

    /// Runs one attempt: gathers, sends the offer (`offer` builds its push from the attempt
    /// id, the `ice` and the expiry; it throws `.channel(.tooLarge)` for one that doesn't
    /// fit, which then loses candidates from the end), repeats it while no answer comes,
    /// applies the answer and waits for the data channel, then runs `then` over it.
    func attempt<T: Sendable>(
        hostKey: P256.Signing.PublicKey, mode: InternetAnswers.Mode, progress: @escaping @Sendable (InternetProgress) -> Void,
        offer: (Data, Ice, UInt64) throws(ConnectionError) -> PushBody,
        then: (any InternetAttempt, String) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> Outcome<T> {
        let id = Data((0..<16).map { _ in UInt8.random(in: .min ... .max) })
        let start = ContinuousClock.now
        let openBy = start + timing.expiry
        // The same instant on the wall clock, for the message.
        let expires = unixNow() + UInt64(timing.expiry.components.seconds)
        let transport = try begin()
        do throws(ConnectionError) {
            let events = try answers.open(host: hostKey, mode: mode, attempt: id)
            defer { answers.close(host: KeyID(publicKey: hostKey), attempt: id) }
            var ice = try await transport.gathered()
            func build() throws(ConnectionError) -> PushBody {
                while true {
                    do throws(ConnectionError) {
                        return try offer(id, ice, expires)
                    } catch .channel(.tooLarge) {
                        guard ice.dropOne() else { throw .unexpected("push_too_large: the offer doesn't fit a push") }
                    }
                }
            }
            try await send(try build())
            progress(.offered)

            var resendAt = start + timing.noAnswer
            var backoff = timing.resend
            var told = false
            var answer: Ice?
            while answer == nil {
                let now = ContinuousClock.now
                if now >= openBy { throw ConnectionError.noAnswer }
                switch try await next(events, until: min(resendAt, openBy)) {
                case .reply(.answer(let theirs))?:
                    answer = theirs
                case .reply(.reject(let code))?:
                    throw Self.rejected(code)
                case .tick?, nil:
                    let now = ContinuousClock.now
                    guard now >= resendAt else { continue }
                    if !told {
                        told = true
                        progress(.noAnswerYet)
                    }
                    // Repeated while an answer could still be applied: the same attempt and
                    // ice, with a new message id.
                    if openBy - now > timing.minimumLeft + .seconds(1) {
                        do throws(ConnectionError) { try await send(try build()) } catch {
                            // Lost this time; the attempt goes on.
                        }
                    }
                    resendAt = now + backoff
                    backoff *= 2
                }
            }
            let left = openBy - ContinuousClock.now
            guard left >= timing.minimumLeft else {
                transport.close(.closed)
                return .again
            }
            try transport.apply(remote: answer!, openWithin: min(left, timing.afterAnswer))
            progress(.answered)
            let path = try await transport.opened()
            return .done(try await then(transport, path))
        } catch {
            transport.close(error)
            throw error
        }
    }

    private func send(_ body: PushBody) async throws(ConnectionError) {
        do throws(GatewayError) { try await post(body) } catch {
            throw .network("the push to the Mac didn't go out: \(error)")
        }
    }

    /// The next event, or `nil` at `deadline`.
    private func next(_ events: Inbox<AttemptEvent>, until deadline: ContinuousClock.Instant) async throws(ConnectionError)
        -> AttemptEvent?
    {
        let timer = Task {
            try? await Task.sleep(until: deadline)
            events.append(.tick)
        }
        defer { timer.cancel() }
        let event = try await events.next()
        return event == .tick ? nil : event
    }

    static func rejected(_ code: String) -> ConnectionError {
        switch code {
        case "busy": .network("the Mac is busy with other connections")
        case "revoked": .channel(.aborted("this device was removed at the Mac"))
        case "pairing_closed": .pairingRefused("the pairing code has been used or has expired; show a new one")
        default: .unexpected("the Mac refused the connection (\(code))")
        }
    }
}

extension SignalMessage {
    /// `rtc.offer`, for `attempt` (16 bytes): it expires with the attempt.
    public static func rtcOffer(attempt: Data, ice: Ice, expires: UInt64, reply: Signed?) -> Data {
        var fields: [(String, JSONText)] = [
            ("t", .string("rtc.offer")), ("id", .string(PushBody.randomID())), ("expires", .uint(expires)),
            ("attempt", .string(Base64URL.encode(attempt))), ("ice", ice.jsonText),
        ]
        if let reply { fields.append(("reply", reply.json)) }
        return Data(JSONText.object(fields).serialized.utf8)
    }

    /// `pair.offer` for the link's ticket, with the device's keys and the proof of `T`:
    /// `HMAC-SHA-256(T, "rca-pair-offer/1" || attempt || sign_key || box_key ||
    /// SHA-256(reply.body || "." || reply.sig))`.
    public static func pairOffer(
        attempt: Data, ice: Ice, expires: UInt64, reply: Signed, link: PairingLink, keys: DeviceKeys
    ) throws(RCAError) -> Data {
        let signKey = keys.signer.publicKey.sec1
        let boxKey = keys.boxKey.x963Representation
        let proof = pairOfferProof(ticket: link.ticket, attempt: attempt, signKey: signKey, boxKey: boxKey, reply: reply)
        let fields: [(String, JSONText)] = [
            ("t", .string("pair.offer")), ("id", .string(PushBody.randomID())), ("expires", .uint(expires)),
            ("attempt", .string(Base64URL.encode(attempt))), ("ice", ice.jsonText), ("reply", reply.json),
            ("ticket", .string(Base64URL.encode(Data(SHA256.hash(data: link.ticket))))),
            ("sign_key", .string(Base64URL.encode(signKey))), ("box_key", .string(Base64URL.encode(boxKey))),
            ("proof", .string(Base64URL.encode(proof))),
        ]
        return Data(JSONText.object(fields).serialized.utf8)
    }

    static func pairOfferProof(ticket: Data, attempt: Data, signKey: Data, boxKey: Data, reply: Signed) -> Data {
        var mac = HMAC<SHA256>(key: SymmetricKey(data: ticket))
        mac.update(data: Data("rca-pair-offer/1".utf8))
        mac.update(data: attempt)
        mac.update(data: signKey)
        mac.update(data: boxKey)
        mac.update(data: Data(SHA256.hash(data: Data((reply.body + "." + reply.sig).utf8))))
        return Data(mac.finalize())
    }
}

extension SealedPush {
    /// Seals a `pair.offer` to the host of `link` and wraps it as an urgent `sealed` push
    /// with the link's pairing address, signed with the pairing push key derived from the
    /// ticket. Checks both budgets.
    public static func toPairing(
        _ message: Data, link: PairingLink, keys: DeviceKeys, now: UInt64 = unixNow()
    ) throws(Failure) -> PushBody {
        let sender = PushBytes.pairPushKey(ticket: link.ticket)
        guard let signed = link.pairingAddress, let address = try? Address(signed),
              (try? address.binding.ownerKey())?.sec1 == link.hostKey.sec1,
              (try? address.senderKey())?.sec1 == sender.publicKey.sec1,
              address.body.purpose == .pair, address.binding.app == PairedHost.hostSlot, address.valid(at: now)
        else { throw .noAddress }
        let sealed: Data
        do {
            sealed = try Sealed.seal(
                .command, hostID: link.hostID, deviceID: keys.id, signer: keys.signer, recipient: link.boxKey,
                payload: message)
        } catch {
            throw .crypto(error)
        }
        let text = Base64URL.encode(sealed)
        let from = keys.id.text
        let request = RequestBody(
            kind: "sealed", urgent: true, from: from, expires: min(now + PushLifetime.request, address.expires),
            payload: .string(text))
        let body: PushBody
        do { body = try PushBody(sender: sender, address: signed, request: request) } catch { throw .crypto(error) }
        guard PushBudget.fits(body, app: address.binding.app, urgent: true, from: from, sealed: text) else {
            throw .tooLarge
        }
        return body
    }

    /// Opens a sealed push from the host whose pinned key is `hostKey`, such as one this
    /// device is pairing with.
    public static func fromHost(
        _ sealed: Data, hostKey: P256.Signing.PublicKey, deviceID: KeyID, box: P256.KeyAgreement.PrivateKey
    ) throws(RCAError) -> Data {
        try Sealed.open(.push, hostID: KeyID(publicKey: hostKey), deviceID: deviceID, sender: hostKey, recipient: box, sealed: sealed)
    }
}
