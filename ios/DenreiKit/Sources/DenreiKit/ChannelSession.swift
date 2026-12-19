import CryptoKit
import Foundation
import Network
import Synchronization

/// When to acknowledge received records (docs/spec/05-protocol.md#records): every record
/// carries an ack, and a side with nothing to send sends an ack-only record (empty
/// plaintext) 1 s after receiving records, or at once when 32 records or 1 MiB are
/// unacknowledged.
struct AckState {
    enum Action: Equatable {
        /// Send an ack-only record now.
        case ackNow
        /// Send one after `delay` unless something else is sent first.
        case startTimer
        /// A timer is already running.
        case none
    }

    var maxRecords = 32
    var maxBytes = 1024 * 1024
    var delay: Duration = .seconds(1)

    private(set) var records = 0
    private(set) var bytes = 0

    /// A record with an application message arrived (ack-only records don't count).
    mutating func received(recordBytes: Int) -> Action {
        records += 1
        bytes += recordBytes
        if records >= maxRecords || bytes >= maxBytes { return .ackNow }
        return records == 1 ? .startTimer : .none
    }

    /// A record went out: it carried the ack.
    mutating func sent() {
        records = 0
        bytes = 0
    }

    var pending: Bool { records > 0 }
}

/// The channel's timers (docs/spec/04-transport.md#limits).
struct ChannelTimers: Sendable {
    /// Time from sending M1 to the daemon's answer.
    var handshake: Duration = .seconds(5)
    /// An empty record goes out when nothing was sent for this long.
    var keepalive: Duration = .seconds(20)
    /// The connection is closed when nothing was heard for this long.
    var silence: Duration = .seconds(45)
    /// Time from sending `hello` to the daemon's `welcome`.
    var welcome: Duration = .seconds(10)
}


/// An encrypted channel to the daemon: the handshake, then application messages in
/// records, acknowledged by the spec's rules and kept alive with empty records.
///
/// Incoming messages arrive on `messages`, one UTF-8 JSON object each (see `ServerMessage`).
/// Each message opened goes at once into a queue of the channel, not of the transport, so
/// records are read off the transport whatever the reader is doing, and a message once
/// acknowledged isn't lost with the transport (docs/spec/05-protocol.md#records).
///
/// A channel made by a device handshake outlives its transport
/// (docs/spec/06-security.md#channel-resumption). When the transport is lost (it broke, went
/// silent, or carried a record that can't be authenticated), the channel is kept with the
/// records it sent and the messages it received: `messages` throws the reason once the
/// messages before it are read, and `resume(at:)` (or `reconnect`) moves the channel to a
/// new transport. The channel ends on an authenticated error, on `close()`, and when a
/// resumption is refused; `messages` then throws the reason, or finishes after `close()`. A
/// pairing channel ends with its transport. Dropping the session closes it.
public actor ChannelSession {
    /// More than this many bytes of messages waiting for the reader end the channel.
    static let maxWaiting = 8 * 1024 * 1024
    /// Records sent again after a resumption go in batches of at most this much, each
    /// written before the next.
    static let resendBatch = (count: 128, bytes: 2 * 1024 * 1024)

    /// The six words of the handshake transcript, compared with the Mac's while pairing.
    public nonisolated let fingerprint: [String]
    /// The handshake transcript hash.
    nonisolated let th3: Data
    /// Whether the channel can move to another transport: one made by a device handshake.
    public nonisolated let resumable: Bool
    private nonisolated let deviceID: KeyID

    /// What the reader gets: a message, or the point where the transport with this id was
    /// lost.
    enum Incoming: Sendable {
        case message(Data)
        case lost(ConnectionError, Int)

        var size: Int { if case .message(let data) = self { data.count } else { 0 } }
    }

    private nonisolated let inbox = Inbox<Incoming>(size: { $0.size })
    /// Gets one item when the first record after the handshake has opened: the daemon's first
    /// authenticated record on this channel.
    private nonisolated let firstRecord = Inbox<Void>()
    private var heardRecord = false
    nonisolated let timers: ChannelTimers
    private let channel: Channel
    private var ack: AckState
    private var ackTimer: Task<Void, Never>?
    /// Tells a timer that has already fired from the current one.
    private var ackGeneration = 0
    /// When the last record went out, for the keepalive.
    private var lastSent = ContinuousClock.now
    private var liveness: Task<Void, Never>?
    /// Why the channel ended, once it has.
    public private(set) var closeReason: ConnectionError?

    /// A transport carrying the channel.
    private struct Link {
        let id: Int
        let transport: any FrameTransport
        /// When the daemon was last heard from on it; updated by its reading loop.
        let hearing: HearingClock
    }

    /// The transport carrying the channel, if any.
    private var link: Link?
    private var links = 0
    /// Why the last transport was lost, while the channel has none.
    public private(set) var transportLost: ConnectionError?
    /// The id of that transport.
    private var lostLink: Int?
    /// Between R3 and R4: senders wait for the new transport.
    private var switching = false
    /// After R4, the transport whose records are sent again: until they have all been
    /// written, nothing new goes out on it, acknowledgements included.
    private var resendingOn: Int?
    private var resending: Bool { resendingOn != nil && resendingOn == link?.id }
    /// The transport of the resumption under way, until it carries the channel or is let
    /// go: closed if the channel ends meanwhile.
    private var candidate: (any FrameTransport)?
    /// A sender's claim is being asked, or was given and its message isn't sealed yet: no
    /// acknowledgement goes meanwhile, so the room the message had is still there (the
    /// message itself carries the ack).
    private var claiming = false
    /// Counts the resumptions that moved the channel (R4 checked): resumptions racing on
    /// several transports pass the count they started from, and once one has moved the
    /// channel, the others send nothing.
    private(set) var resumptions = 0
    /// A resumption is under way: others wait for it to end (one at a time).
    private var resuming = false
    /// Resumptions waiting for their turn, first come first served: woken with `true` when
    /// the turn is theirs, or `false` when they are to give up (the channel ended, their
    /// deadline passed, their task was cancelled).
    private var resumeWaiters: [(id: Int, turn: CheckedContinuation<Bool, Never>)] = []
    private var resumeTickets = 0
    /// Where the transport reached the host, if the path has an address.
    private nonisolated let address: Mutex<String?>

    /// Senders waiting for room in the window or the transport's queue, or for a transport,
    /// first come first served.
    private var senders: [Int] = []
    private var wakeups: [CheckedContinuation<Void, Never>] = []
    private var tickets = 0
    /// The transport whose send queue a task watches for room, and since when.
    private var awaitingRoom: (link: Int, since: ContinuousClock.Instant)?
    /// An ack-only record is due and waits for that room or for a claim's answer, unless a
    /// message carries the acknowledgement first.
    private var ackDeferred = false
    /// The room just made is for the first sender, until it has looked: an ack-only record
    /// due meanwhile is deferred.
    private var roomReserved = false

    private init(
        transport: any FrameTransport, channel: Channel, mode: HandshakeMode, deviceID: KeyID, ack: AckState,
        timers: ChannelTimers
    ) {
        self.channel = channel
        self.ack = ack
        self.timers = timers
        self.deviceID = deviceID
        resumable = mode == .device
        fingerprint = channel.fingerprint
        th3 = channel.th3
        address = Mutex(transport.remoteAddress)
        link = Link(id: 0, transport: transport, hearing: HearingClock())
    }

    deinit {
        inbox.finish(.closed)
        link?.transport.close(.closed)
        ackTimer?.cancel()
        liveness?.cancel()
        for w in wakeups { w.resume() }
        for w in resumeWaiters { w.turn.resume(returning: false) }
    }

    /// Incoming application messages. One reader at a time; iterating keeps the session alive.
    public nonisolated var messages: Messages { Messages(session: self) }

    public struct Messages: AsyncSequence, Sendable {
        public typealias Element = Data
        public typealias Failure = ConnectionError
        let session: ChannelSession

        public func makeAsyncIterator() -> AsyncIterator { AsyncIterator(session: session) }

        /// Ends after `close()` or when the channel ends (by throwing its reason), and when
        /// its transport is lost (by throwing that reason: the channel is kept, and once it
        /// is resumed a new iterator goes on with the messages after it); after that it
        /// returns `nil`. Cancelling the task that waits for a message closes the session,
        /// and the iterator then returns `nil`.
        public struct AsyncIterator: AsyncIteratorProtocol {
            /// Held so that iterating keeps the session alive.
            let session: ChannelSession
            private var finished = false

            init(session: ChannelSession) {
                self.session = session
            }

            public mutating func next() async throws(ConnectionError) -> Data? {
                try await next(isolation: nil)
            }

            public mutating func next(isolation actor: isolated (any Actor)?) async throws(ConnectionError) -> Data? {
                guard !finished else { return nil }
                do {
                    if let message = try await Self.read(session) { return message }
                    finished = true
                    return nil
                } catch {
                    finished = true
                    throw error
                }
            }

            private static func read(_ session: ChannelSession) async throws(ConnectionError) -> Data? {
                while true {
                    let item: Incoming
                    do throws(ConnectionError) {
                        item = try await session.inbox.next()
                    } catch .closed {
                        // Closed here, or the reading task was cancelled: either way the
                        // session is done.
                        await session.close()
                        return nil
                    }
                    switch item {
                    case .message(let data): return data
                    case .lost(let reason, let id):
                        // A loss the channel has recovered from since tells nothing.
                        if await session.isCurrentLoss(id) { throw reason }
                    }
                }
            }
        }
    }

    /// The next message, for the steps of connecting: a lost transport throws its reason.
    nonisolated func nextMessage() async throws(ConnectionError) -> Data {
        while true {
            switch try await inbox.next() {
            case .message(let data): return data
            case .lost(let reason, _): throw reason
            }
        }
    }

    /// Runs the handshake over a new connection and starts reading. The whole handshake,
    /// up to M3 being written, has one deadline. A cancelled task stops before M1 and before
    /// M3, so a pairing given up after M2 doesn't use up the ticket. `sendingM3` runs just
    /// before the last cancellation check, so whoever cancels and then finds it hasn't run
    /// knows M3 never left.
    static func open(
        over transport: any FrameTransport, mode: HandshakeMode, hostKey: P256.Signing.PublicKey,
        deviceID: KeyID, auth: DeviceAuth, ack: AckState = AckState(), timers: ChannelTimers = ChannelTimers(),
        sendingM3: (@Sendable () -> Void)? = nil
    ) async throws(ConnectionError) -> ChannelSession {
        do throws(ConnectionError) {
            let channel = try await withDeadline(transport, timers.handshake, "the daemon's handshake") {
                () async throws(ConnectionError) -> Channel in
                try transport.checkCancellation()
                let handshake = DeviceHandshake.start(mode: mode, hostKey: hostKey, deviceID: deviceID)
                try transport.send(handshake.m1)
                let m2 = try await transport.receive()
                let m3: Data
                let channel: Channel
                do throws(DenreiError) {
                    (m3, channel) = try handshake.finish(m2: m2, auth: auth)
                } catch {
                    throw .channel(error)
                }
                // Checked and sent in one synchronous step: nothing can run in between, so a
                // pairing cancelled before this point sends no M3. (One cancelled after it
                // has already handed M3 to the network.)
                sendingM3?()
                try transport.checkCancellation()
                try transport.send(m3)
                // A connection that failed meanwhile shows here, not after this candidate won.
                try await transport.flush()
                return channel
            }
            let session = ChannelSession(
                transport: transport, channel: channel, mode: mode, deviceID: deviceID, ack: ack, timers: timers)
            await session.begin()
            return session
        } catch {
            transport.close(error)
            throw error
        }
    }

    /// The peer's address (`ip:port`) on the current or last transport, if the path has one.
    public nonisolated var remoteAddress: String? { address.withLock { $0 } }

    /// Whether the channel is kept without a transport, to be resumed.
    public var kept: Bool { closeReason == nil && resumable && link == nil }

    /// Whether the channel is without a transport since the transport `id` was lost.
    private func isCurrentLoss(_ id: Int) -> Bool { transportLost != nil && lostLink == id }

    private func begin() {
        if let link { startReading(link) }
        // The keepalive and the silence limit. Holds the session only while it checks.
        liveness = Task { [weak self] in
            while true {
                guard let due = await self?.livenessDue() else { return }
                do { try await Task.sleep(until: due) } catch { return }
                guard await self?.checkLiveness() == true else { return }
            }
        }
    }

    /// When the keepalive or the silence limit is next due, or `nil` once the session has
    /// ended. Without a transport, a look a keepalive interval later.
    private func livenessDue() -> ContinuousClock.Instant? {
        guard closeReason == nil else { return nil }
        guard let link else { return .now + timers.keepalive }
        // While records are sent again, or while an ack-only record is already deferred, no
        // keepalive goes: only silence is watched.
        let due = (resending || ackDeferred ? ContinuousClock.now : lastSent) + timers.keepalive
        let silentAt = link.hearing.withLock { $0.silentAt(limit: timers.silence) }
        return min(due, silentAt ?? due, stuckAt(link) ?? due)
    }

    /// Lets a silent transport go, or keeps a quiet one alive. False once the session has
    /// ended.
    private func checkLiveness() -> Bool {
        guard closeReason == nil else { return false }
        guard let link else { return true }
        let now = ContinuousClock.now
        if link.hearing.withLock({ $0.isSilent(now: now, limit: timers.silence) }) {
            lose(link.id, .timeout("the Mac (nothing heard for \(timers.silence.components.seconds) s)"))
            return closeReason == nil
        }
        if let stuckAt = stuckAt(link), now >= stuckAt {
            lose(link.id, .timeout("the Mac to take what was sent (for \(timers.silence.components.seconds) s)"))
            return closeReason == nil
        }
        if now >= lastSent + timers.keepalive { sendAck() }
        return closeReason == nil
    }

    /// When a transport whose queue stays half full or more is let go: writing one frame
    /// makes room, so nothing was written for as long as silence may last.
    private func stuckAt(_ link: Link) -> ContinuousClock.Instant? {
        guard let awaitingRoom, awaitingRoom.link == link.id, !link.transport.hasRoom else { return nil }
        return awaitingRoom.since + timers.silence
    }

    /// Reads frames until the transport ends or is let go. The loop holds the session only
    /// while it handles a frame, so a session nobody holds goes away (and its deinit closes
    /// it).
    private nonisolated func startReading(_ link: Link) {
        link.transport.observe(link.hearing)
        Task { [weak self] in
            while true {
                let frame: Data
                do throws(ConnectionError) {
                    frame = try await link.transport.receive()
                } catch {
                    await self?.lose(link.id, error)
                    return
                }
                link.hearing.withLock { $0.last = .now }
                guard await self?.accept(frame, on: link.id) == true else { return }
            }
        }
    }

    /// Sends one application message (UTF-8 JSON, at most 256 KiB), first waiting, in turn
    /// with other senders, until it fits the window (docs/spec/05-protocol.md#records) and
    /// the transport's queue has room, and, during a resumption, for the new transport. Once
    /// sealed, it goes out: on the transport, or again after a resumption if the transport
    /// is lost meanwhile. Throws, sending nothing, while the channel has no transport, and
    /// with `.closed` when the task is cancelled while it waits.
    public func send(json: Data) async throws(ConnectionError) {
        _ = try await send(json: json, if: nil)
    }

    /// As `send(json:)`, but once the message's turn comes and it fits, `claim` is asked
    /// whether it is to go, right before it is sealed (no other message goes meanwhile).
    /// False: nothing is sealed, and this returns false. Once claimed, the message goes
    /// whatever happens next, unless the channel ends: on this transport, or after a
    /// resumption if it is lost meanwhile.
    public func send(json: Data, if claim: (@Sendable () async -> Bool)?) async throws(ConnectionError) -> Bool {
        guard json.count <= Channel.maxPlaintext else { throw .channel(.tooLarge) }
        tickets += 1
        let ticket = tickets
        senders.append(ticket)
        defer {
            if senders.first == ticket { roomReserved = false }
            senders.removeAll { $0 == ticket }
            wakeSenders()
            if senders.isEmpty, ackDeferred { sendAck() }
        }
        var claimed = false
        defer { if claimed { claiming = false } }
        while true {
            if let closeReason { throw closeReason }
            if claimed {
                // It goes: now, or (sealed while the channel has no transport) when the
                // resumption sends the records again. Still first in turn, so the room it
                // had is still there (acknowledgements don't take it, and the transport's queue
                // keeps some).
                if !resending, channel.fits(json.count) { break }
            } else {
                if senders.first == ticket { roomReserved = false }
                // Given up while waiting: nothing was sealed.
                if Task.isCancelled { throw .closed }
                if link == nil, !switching { throw transportLost ?? .notConnected }
                if let link, !resending, senders.first == ticket, channel.fits(json.count), hasRoom(link) {
                    guard let claim else { break }
                    claiming = true
                    let granted = await claim()
                    guard granted else {
                        (claiming, roomReserved) = (false, false)
                        if ack.pending || ackDeferred, closeReason == nil { sendAck() }
                        return false
                    }
                    claimed = true
                    continue
                }
                // The window is full, so this message doesn't carry the acknowledgement.
                if ackDeferred, let link, senders.first == ticket, !channel.fits(json.count) {
                    sendAck()
                    // The transport may be gone now: don't wait for a wakeup that has been.
                    if self.link?.id != link.id { continue }
                }
            }
            await waitForWakeup()
        }
        let record: Data
        do throws(DenreiError) {
            record = try channel.seal(json)
        } catch {
            finish(.channel(error))
            throw .channel(error)
        }
        if link != nil {
            write(record)
            recordSent()
        }
        return true
    }

    /// Sends one application message, such as `Hello` or `Command`.
    public func send(_ message: some Encodable & Sendable) async throws(ConnectionError) {
        let json: Data
        do { json = try JSONEncoder().encode(message) } catch { throw .unexpected("cannot encode \(type(of: message))") }
        try await send(json: json)
    }

    /// Writes a sealed record on the transport. One the transport doesn't take is kept, and
    /// goes after a resumption.
    private func write(_ record: Data) {
        guard let link else { return }
        do throws(ConnectionError) { try link.transport.send(record) } catch {
            lose(link.id, error)
        }
    }

    /// Whether the transport's send queue has room now. If not, senders and a deferred
    /// ack-only record go on once it has.
    private func hasRoom(_ link: Link) -> Bool {
        if link.transport.hasRoom {
            // Something was written since, though the watching task hasn't said so yet.
            if awaitingRoom?.link == link.id { awaitingRoom?.since = .now }
            return true
        }
        if awaitingRoom?.link != link.id {
            awaitingRoom = (link.id, .now)
            Task { [weak self] in
                await link.transport.waitForRoom()
                await self?.roomMade(on: link.id)
            }
        }
        return false
    }

    private func roomMade(on id: Int) {
        guard awaitingRoom?.link == id else { return }
        awaitingRoom = nil
        // A sender that can go carries the acknowledgement, and goes first: acknowledgements
        // of what keeps arriving would otherwise take the room each time.
        roomReserved = !senders.isEmpty
        wakeSenders()
        if senders.isEmpty, ackDeferred { sendAck() }
    }

    /// Waits for `wakeSenders`, or until the task is cancelled.
    private func waitForWakeup() async {
        await withTaskCancellationHandler {
            await withCheckedContinuation { wakeups.append($0) }
        } onCancel: {
            Task { await self.wakeSenders() }
        }
    }

    /// Sends and flushes waiting for `wakeSenders`, for tests.
    var waitingForWakeup: Int { wakeups.count }

    private func wakeSenders() {
        let waiting = wakeups
        wakeups = []
        for w in waiting { w.resume() }
    }

    /// Waits until everything sent so far has been written to the transport, for example
    /// before closing: after a resumption, the records sent again too. During one, it waits
    /// for the new transport, as `send` does. Throws the reason once the channel has ended or
    /// is without a transport, and `.closed` when the task is cancelled while it waits.
    public func flush() async throws(ConnectionError) {
        while true {
            if let closeReason { throw closeReason }
            if Task.isCancelled { throw .closed }
            if link == nil, !switching { throw transportLost ?? .notConnected }
            if let link, !resending {
                // The channel may leave that transport meanwhile, for one its records go on
                // again (then those are waited for) or for none (then this throws).
                do throws(ConnectionError) {
                    try await link.transport.flush()
                    if !resumable || self.link?.id == link.id { return }
                } catch {
                    if Task.isCancelled || self.link?.id == link.id { throw error }
                }
                continue
            }
            await waitForWakeup()
        }
    }

    /// Ends the session. `messages` finishes without an error.
    public func close() {
        finish(.closed)
    }

    func end(_ reason: ConnectionError) {
        finish(reason)
    }

    /// Lets the transport go and keeps the channel, to be resumed on another (the app goes
    /// to the background, or the network changed). A pairing channel ends.
    public func detach(_ reason: ConnectionError) {
        guard let link else { return }
        lose(link.id, reason)
    }

    /// Lets the transport `id` go, if it still carries the channel.
    func detach(_ reason: ConnectionError, link id: Int) {
        lose(id, reason)
    }

    /// Handles a frame from the transport `id`. False once nothing more is read from it.
    private func accept(_ frame: Data, on id: Int) -> Bool {
        guard closeReason == nil, link?.id == id else { return false }
        let plaintext: Data?
        do throws(DenreiError) {
            plaintext = try channel.open(frame)
        } catch {
            if Channel.closesTransport(error) {
                lose(id, .channel(error))
            } else {
                finish(.channel(error))
            }
            return false
        }
        // The peer's acknowledgement may have made room in the window.
        if !wakeups.isEmpty { wakeSenders() }
        if !heardRecord {
            heardRecord = true
            firstRecord.append(())
        }
        // A duplicate, or an ack-only record.
        guard let plaintext, !plaintext.isEmpty else { return true }
        // A message that isn't valid ends the channel (one of a type this version doesn't
        // know is valid): it is acknowledged from here, so it can't be dropped later.
        guard String(data: plaintext, encoding: .utf8) != nil, (try? ServerMessage(json: plaintext)) != nil else {
            finish(.unexpected("a message that is not valid"))
            return false
        }
        // Received, and acknowledged from now on: into the channel's queue in this same step.
        inbox.append(.message(plaintext))
        guard inbox.bytes <= Self.maxWaiting else {
            finish(.unexpected("more than 8 MiB of messages wait for the app"))
            return false
        }
        switch ack.received(recordBytes: frame.count) {
        case .ackNow: sendAck()
        case .startTimer:
            let (delay, generation) = (ack.delay, ackGeneration)
            ackTimer = Task { [weak self] in
                do { try await Task.sleep(for: delay) } catch { return }
                await self?.ackTimerFired(generation)
            }
        case .none: break
        }
        return link?.id == id
    }

    func ackTimerFired(_ generation: Int) {
        // A timer that woke after a send already carried its ack belongs to an older batch.
        if generation == ackGeneration, ack.pending, closeReason == nil { sendAck() }
    }

    /// An ack-only record. Without a transport there is none to send: R3 of the resumption
    /// carries the acknowledgement. While the transport's queue has no room, it waits.
    private func sendAck() {
        guard let link, !resending else { return }
        // Room the watching task is about to report is for a sender that waits.
        let awaited = awaitingRoom?.link == link.id && !senders.isEmpty
        guard !claiming, !roomReserved, !awaited, hasRoom(link) else {
            ackDeferred = true
            return
        }
        let record: Data
        do throws(DenreiError) { record = try channel.seal(Data()) } catch .stalled {
            // The daemon acknowledges nothing: the transport goes, the channel stays.
            lose(link.id, .channel(.stalled))
            return
        } catch {
            finish(.channel(error))
            return
        }
        write(record)
        recordSent()
    }

    /// A record went out: it carried the ack, and keeps the transport alive.
    private func recordSent() {
        lastSent = .now
        ack.sent()
        ackDeferred = false
        ackGeneration += 1
        ackTimer?.cancel()
        ackTimer = nil
    }

    /// The transport `id` was lost: the channel is kept without it, or ends if it can't move
    /// to another.
    private func lose(_ id: Int, _ reason: ConnectionError) {
        guard closeReason == nil, let link, link.id == id else { return }
        guard resumable else {
            finish(reason)
            return
        }
        self.link = nil
        link.transport.close(reason)
        detached(reason, id)
    }

    /// The channel has no transport now, since the transport `id` was lost for `reason`:
    /// the reader learns it in turn.
    private func detached(_ reason: ConnectionError, _ id: Int) {
        transportLost = reason
        lostLink = id
        inbox.append(.lost(reason, id))
        wakeSenders()
    }

    private func finish(_ reason: ConnectionError) {
        guard closeReason == nil else { return }
        closeReason = reason
        ackTimer?.cancel()
        liveness?.cancel()
        link?.transport.close(reason)
        link = nil
        candidate?.close(reason)
        candidate = nil
        inbox.finish(reason)
        firstRecord.finish(reason)
        wakeSenders()
        let waiters = resumeWaiters
        resumeWaiters = []
        for w in waiters { w.turn.resume(returning: false) }
    }

    /// Waits for the daemon's first authenticated record on this channel (an acknowledgement
    /// counts). During pairing, it shows that this channel's handshake won the ticket. Throws
    /// the reason the session ended, if it ends first. One waiter at a time.
    nonisolated func heardFromDaemon() async throws(ConnectionError) {
        try await firstRecord.next()
    }

    // MARK: Resumption

    /// How a resumption ended, when it didn't throw.
    public enum ResumeOutcome: Sendable, Equatable {
        /// The channel runs on the new transport.
        case resumed
        /// The host answered R1 with an `abort` (this time, or for a resumption before it):
        /// it doesn't keep the channel, which has ended. The transport stays open, for M1
        /// within the same 5 s.
        case refused(String)
    }

    /// Hands the turn to the resumption that has waited longest, or frees it.
    private func nextResumption() {
        if resumeWaiters.isEmpty {
            resuming = false
        } else {
            resumeWaiters.removeFirst().turn.resume(returning: true)
        }
    }

    /// Takes the turn to resume, waiting for it if another resumption has it. False if the
    /// waiting was given up.
    private func takeTurn(_ ticket: Int) async -> Bool {
        guard resuming else {
            resuming = true
            return true
        }
        return await withTaskCancellationHandler {
            await withCheckedContinuation { resumeWaiters.append((ticket, $0)) }
        } onCancel: {
            Task { await self.giveUpTurn(ticket) }
        }
    }

    /// A resumption that waits for its turn gives up: its deadline passed, or it was
    /// cancelled.
    private func giveUpTurn(_ ticket: Int) {
        guard let i = resumeWaiters.firstIndex(where: { $0.id == ticket }) else { return }
        resumeWaiters.remove(at: i).turn.resume(returning: false)
    }

    /// Moves the channel to a new TCP connection to `endpoint` (see `resume(over:)`). A
    /// refused resumption closes the connection.
    public func resume(at endpoint: NWEndpoint) async throws(ConnectionError) -> ResumeOutcome {
        guard closeReason == nil, resumable else { throw closeReason ?? .closed }
        let transport = try await TCPTransport.connect(to: endpoint)
        let outcome = try await resume(over: transport)
        if case .refused = outcome { transport.close(.closed) }
        return outcome
    }

    /// Moves the channel to `transport` (see `move(over:)`).
    func resume(
        over transport: any FrameTransport, epoch: Int? = nil, deadline: ContinuousClock.Instant? = nil
    ) async throws(ConnectionError) -> ResumeOutcome {
        switch try await move(over: transport, epoch: epoch, deadline: deadline) {
        case .moved: .resumed
        case .refused(let why): .refused(why)
        }
    }

    /// What a resumption that didn't throw gave.
    enum Move: Sendable {
        /// The channel runs on the new transport, which has this id in the session.
        case moved(link: Int)
        /// As `ResumeOutcome.refused`.
        case refused(String)
    }

    /// Moves the channel to `transport` (docs/spec/06-security.md#channel-resumption): R1,
    /// R2 checked, R3, R4 checked; then the records the host is missing go again, byte for
    /// byte, before new ones. Sending R3 is the switch: no other transport carries the
    /// channel after it. The exchange has the handshake's time, until `deadline` (by
    /// default, from the call). A failure closes `transport` and keeps the channel (without
    /// a transport once past R3), to resume with a new R1; an authenticated error ends it.
    /// One resumption at a time: another waits until this one has ended. `epoch`: the
    /// `resumptions` count the caller started from; once another resumption has moved the
    /// channel since, this one throws `.closed`, sending nothing. Returns once R4 is
    /// checked: the records go again meanwhile, and failing to send them loses the new
    /// transport.
    func move(
        over transport: any FrameTransport, epoch: Int? = nil, deadline: ContinuousClock.Instant? = nil
    ) async throws(ConnectionError) -> Move {
        let what = "the daemon's resumption"
        let deadline = deadline ?? ContinuousClock.now + timers.handshake
        resumeTickets += 1
        let ticket = resumeTickets
        let timer = Task {
            do { try await Task.sleep(until: deadline) } catch { return }
            transport.close(.timeout(what))
            self.giveUpTurn(ticket)
        }
        defer { timer.cancel() }
        let turn = await takeTurn(ticket)
        if case .channel(.aborted(let why))? = closeReason {
            if turn { nextResumption() }
            return .refused(why)
        }
        guard turn, closeReason == nil, resumable, epoch.map({ $0 == resumptions }) ?? true,
              ContinuousClock.now < deadline
        else {
            if turn { nextResumption() }
            transport.close(.closed)
            if ContinuousClock.now >= deadline { throw .timeout(what) }
            throw closeReason ?? .closed
        }
        defer { nextResumption() }
        // Closed if the channel ends meanwhile.
        candidate = transport
        defer { candidate = nil }
        /// The new transport's id, from the switch on.
        var switchedTo: Int?
        do throws(ConnectionError) {
            try transport.checkCancellation()
            let start = DeviceResume.start(channel, deviceID: deviceID)
            try transport.send(start.r1)
            let r2 = try await transport.receive()
            if let closeReason { throw closeReason }
            guard ContinuousClock.now < deadline else { throw .timeout(what) }
            if let why = Resumption.aborted(r2) {
                // The host doesn't keep the channel: it ends, and the transport stays.
                candidate = nil
                finish(.channel(.aborted(why)))
                return .refused(why)
            }
            let r3: Data
            let nextH: UInt64
            let confirm: ResumeConfirm
            do throws(DenreiError) {
                (r3, nextH, confirm) = try start.finish(channel, r2: r2)
            } catch .resumePoint {
                finish(.channel(.resumePoint))
                throw .channel(.resumePoint)
            } catch {
                throw .channel(error)
            }
            // The switch, in one synchronous step: R3 goes (acknowledging all received so
            // far), and the old transport no longer carries the channel.
            guard ContinuousClock.now < deadline else { throw .timeout(what) }
            try transport.checkCancellation()
            try transport.send(r3)
            links += 1
            let id = links
            switchedTo = id
            switching = true
            defer {
                switching = false
                wakeSenders()
            }
            if let old = link {
                link = nil
                old.transport.close(.closed)
            }
            recordSent()
            let r4 = try await transport.receive()
            if let closeReason { throw closeReason }
            do throws(DenreiError) { try confirm.check(channel, r4: r4) } catch { throw .channel(error) }
            guard ContinuousClock.now < deadline else { throw .timeout(what) }
            timer.cancel()
            let again: [Data]
            do throws(DenreiError) { again = try channel.resend(from: nextH) } catch {
                finish(.channel(error))
                throw .channel(error)
            }
            // Moved. Read at once (the daemon sends its records again too), but send nothing
            // new, acknowledgements included, before the records sent again.
            let link = Link(id: id, transport: transport, hearing: HearingClock())
            self.link = link
            candidate = nil
            transportLost = nil
            lostLink = nil
            resumptions += 1
            address.withLock { $0 = transport.remoteAddress }
            lastSent = .now
            resendingOn = id
            startReading(link)
            Task { await self.sendAgain(again, on: link) }
            return .moved(link: id)
        } catch {
            transport.close(error)
            // Past the switch, the channel has no transport now.
            if let switchedTo, closeReason == nil, link == nil { detached(error, switchedTo) }
            throw error
        }
    }

    /// After a resumption, sends the records the host is missing on `link`, in batches the
    /// transport's queue takes; then what waited goes. A failure loses the transport.
    private func sendAgain(_ again: [Data], on link: Link) async {
        let transport = link.transport
        do throws(ConnectionError) {
            try await withDeadline(transport, timers.silence, "the records sent again") {
                () async throws(ConnectionError) in
                var (count, bytes) = (0, 0)
                for record in again {
                    if count == Self.resendBatch.count || bytes + record.count > Self.resendBatch.bytes {
                        try await transport.flush()
                        (count, bytes) = (0, 0)
                    }
                    try transport.send(record)
                    count += 1
                    bytes += record.count
                }
            }
        } catch {
            if resendingOn == link.id { resendingOn = nil }
            lose(link.id, error)
            return
        }
        guard resendingOn == link.id else { return }
        resendingOn = nil
        wakeSenders()
        if closeReason == nil, self.link?.id == link.id, ack.pending { sendAck() }
    }
}

extension ChannelSession {
    /// How long to look for the Mac on the local network.
    public static let browseTimeout: Duration = .seconds(10)

    /// A channel to a paired host, opened up to its `welcome`.
    public struct Connected: Sendable {
        public let session: ChannelSession
        /// The daemon's `welcome` (UTF-8 JSON), the first message. `session.messages` goes on
        /// after it.
        public let welcome: Data
        /// Where the host was reached on the local network (`ip:port`), to keep as
        /// `PairedHost.lastAddress`. `nil` over the internet path.
        public let address: String?
        /// The path the channel runs on.
        public let path: ChannelPath
        /// The protocol revision the channel speaks: the lower of the two sides' own.
        public var revision: Int64 = Revisions.current
    }

    /// A kept channel that moved to a new transport.
    public struct Moved: Sendable {
        public let session: ChannelSession
        /// As in `Connected`.
        public let address: String?
        public let path: ChannelPath
        /// The new transport's id in the session.
        let link: Int

        /// Lets the new transport go, if it still carries the channel (not one a later
        /// resumption moved it to): the channel is kept.
        public func detach() async {
            await session.detach(.closed, link: link)
        }
    }

    /// What reconnecting to a paired host gave.
    public enum Reconnection: Sendable {
        /// A new channel, up to its `welcome`.
        case connected(Connected)
        /// The kept channel, resumed: its `messages` go on where they stopped.
        case resumed(Moved)
    }

    /// Connects to a paired host as this device: looks for the host's discovery tags on the
    /// local network (and tries its last address when none answers), runs the device
    /// handshake, sends `hello` and waits for `welcome`. A candidate counts only once its
    /// authenticated `welcome` has arrived; until then the next one is tried.
    public static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, browsing timeout: Duration = browseTimeout
    ) async throws(ConnectionError) -> Connected {
        let fallback = host.lastAddress.flatMap { NWEndpoint(hostPort: $0) }
        guard host.discoveryKey != nil || fallback != nil else {
            throw .unexpected(ConnectionError.Reason.pairAgain)
        }
        return try await LocalPath.first(tags: Set(host.discoveryTags), timeout: timeout, fallback: fallback) {
            endpoint throws(ConnectionError) in try await connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
    }

    /// Connects to a paired host at a known address, such as `127.0.0.1:port` during
    /// development.
    public static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, at endpoint: NWEndpoint
    ) async throws(ConnectionError) -> Connected {
        let transport = try await TCPTransport.connect(to: endpoint)
        return try await connect(to: host, keys: keys, hello: hello, over: transport)
    }

    static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, over transport: any FrameTransport,
        path: ChannelPath = .local, timers: ChannelTimers = ChannelTimers()
    ) async throws(ConnectionError) -> Connected {
        let opened = try await handshake(to: host, keys: keys, over: transport, path: path, timers: timers)
        return try await welcome(opened, hello: hello, enrollment: host.enrollment)
    }

    /// A channel whose device handshake has finished, before `hello`.
    struct Opened: Sendable {
        let session: ChannelSession
        let address: String?
        let path: ChannelPath
    }

    /// What a candidate transport gave: a new channel before `hello`, or the kept one moved
    /// to it.
    enum Established: Sendable {
        case opened(Opened)
        case resumed(Moved)

        /// Lets go of a candidate nobody takes: a new channel closes; the kept one lets its
        /// new transport go, and stays kept.
        func discard() async {
            switch self {
            case .opened(let opened): await opened.session.close()
            case .resumed(let moved): await moved.detach()
            }
        }
    }

    /// A channel to resume, and the `resumptions` count its resumptions start from.
    struct Kept: Sendable {
        let session: ChannelSession
        let epoch: Int

        /// `session` if it is kept without a transport, or with `attached`, one that has a
        /// transport and moves to another.
        init?(_ session: ChannelSession?, attached: Bool = false) async {
            guard let session, session.resumable, await session.closeReason == nil else { return nil }
            if !attached, await !session.kept { return nil }
            self.session = session
            epoch = await session.resumptions
        }
    }

    /// Runs the device handshake over `transport`. In device mode its end decides which path
    /// wins (docs/spec/04-transport.md#signaling, "The winner").
    static func handshake(
        to host: PairedHost, keys: DeviceKeys, over transport: any FrameTransport, path: ChannelPath,
        timers: ChannelTimers = ChannelTimers()
    ) async throws(ConnectionError) -> Opened {
        let session = try await open(
            over: transport, mode: .device, hostKey: host.key, deviceID: keys.id, auth: .key(keys.signer),
            timers: timers)
        return Opened(session: session, address: path == .local ? transport.remoteAddress : nil, path: path)
    }

    /// Resumes `kept` over `transport` when there is one, and otherwise, or once the host
    /// has refused it (an `abort` answering R1, after which M1 follows on the same transport
    /// within what is left of the same 5 s), runs the device handshake. Either end decides
    /// which path wins.
    static func establish(
        to host: PairedHost, keys: DeviceKeys, over transport: any FrameTransport, path: ChannelPath, kept: Kept?,
        timers: ChannelTimers = ChannelTimers()
    ) async throws(ConnectionError) -> Established {
        var timers = timers
        if let kept {
            // The transport is open: the 5 s start now, for R1 and for M1 after a refusal.
            let started = ContinuousClock.now
            switch try await kept.session.move(over: transport, epoch: kept.epoch, deadline: started + timers.handshake) {
            case .moved(let link):
                return .resumed(
                    Moved(
                        session: kept.session, address: path == .local ? transport.remoteAddress : nil, path: path,
                        link: link))
            case .refused:
                timers.handshake -= ContinuousClock.now - started
                guard timers.handshake > .zero else {
                    transport.close(.timeout("the daemon's handshake"))
                    throw .timeout("the daemon's handshake")
                }
            }
        }
        return .opened(try await handshake(to: host, keys: keys, over: transport, path: path, timers: timers))
    }

    /// Sends `hello` on a channel that won, and waits for `welcome`. `enrollment` is the one
    /// this device holds for the host: an `unpaired` in place of `welcome` is acknowledged
    /// only for it (or for any, when it holds none: one stored before enrollments were kept).
    static func welcome(_ opened: Opened, hello: Hello, enrollment held: Int64? = nil) async throws(ConnectionError) -> Connected {
        let session = opened.session
        // The clock as it is sent, not when connecting began (a search, a handshake and an
        // internet attempt come before): the daemon reads the device's offset from it.
        var hello = hello
        hello.clock = Date.now.unixMilliseconds
        do throws(ConnectionError) {
            try await session.send(hello)
            let welcome = try await withDeadline(
                session.timers.welcome, "the daemon's welcome", onTimeout: { reason in Task { await session.end(reason) } }
            ) { () async throws(ConnectionError) -> Data in try await session.nextMessage() }
            if let enrollment = Unpaired.enrollment(welcome) {
                // The Mac removed this device: said on the channel, so it is the Mac's own word.
                // For the pairing held, it is acknowledged (best effort, briefly); either way
                // the channel ends.
                guard held == nil || held == enrollment else { throw .unpaired(enrollment: enrollment) }
                try? await withDeadline(.seconds(2), "the acknowledgement", onTimeout: { reason in
                    Task { await session.end(reason) }
                }) { () async throws(ConnectionError) in
                    try await session.send(json: Unpaired.ack(enrollment: enrollment))
                    try await session.flush()
                }
                throw .unpaired(enrollment: enrollment)
            }
            let revision: Int64
            switch try? ServerMessage(json: welcome) {
            case .welcome(let w)?:
                // A daemon that doesn't refuse this app itself (one older than revisions) but
                // that this app doesn't speak with is too old or too new all the same.
                switch Revisions.fit(.ours, w.revisions) {
                case .speaks(let r): revision = r
                case .peerTooOld: throw .outdated(.mac(name: nil))
                case .peerTooNew: throw .outdated(.app)
                }
            case .refused(let refused)?: throw refused.error
            default: throw .unexpected("expected welcome from the daemon")
            }
            if Task.isCancelled { throw .closed }
            return Connected(
                session: session, welcome: welcome, address: opened.address, path: opened.path, revision: revision)
        } catch {
            await session.end(error)
            throw error
        }
    }
}

/// The Mac's `unpaired` on a device channel, in place of `welcome`, and the device's answer.
enum Unpaired {
    /// The enrollment `{"t":"unpaired","enrollment":N}` names; `nil` for any other message.
    static func enrollment(_ json: Data) -> Int64? {
        struct Message: Decodable {
            let t: String
            let enrollment: Int64
        }
        guard let message = try? JSONDecoder().decode(Message.self, from: json), message.t == "unpaired" else { return nil }
        return message.enrollment
    }

    static func ack(enrollment: Int64) -> Data {
        Data(JSONText.object([("t", .string("unpaired.ack")), ("enrollment", .int(enrollment))]).serialized.utf8)
    }
}
