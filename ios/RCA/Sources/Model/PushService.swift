import CryptoKit
import Foundation
import RCAKit
import UIKit

/// What the build says about push (Info.plist, from Config/*.xcconfig).
struct PushConfig: Equatable {
    /// `sandbox` or `production`.
    var env: String
    /// The binding's topic: the app's bundle ID.
    var topic: String
    /// The gateway; `nil` when the build names none (a host under `.invalid`).
    var gateway: String?

    static var bundle: PushConfig {
        let info = Bundle.main
        let env = info.object(forInfoDictionaryKey: "RCAPushEnvironment") as? String == "production" ? "production" : "sandbox"
        let url = info.object(forInfoDictionaryKey: "RCAGatewayURL") as? String ?? ""
        return PushConfig(env: env, topic: info.bundleIdentifier ?? "com.example.rca", gateway: configured(url))
    }

    /// The gateway URL, unless it is empty or a placeholder.
    static func configured(_ text: String) -> String? {
        let text = text.trimmingCharacters(in: .whitespaces)
        guard let host = URLComponents(string: text)?.host?.lowercased(), !host.isEmpty else { return nil }
        return host == "invalid" || host.hasSuffix(".invalid") ? nil : text
    }
}

/// When to try again: the bind steps and resending addresses. Times are Unix seconds.
struct PushSchedule: Equatable {
    /// A challenge is answered within this long of its `t` (the gateway takes 10 minutes).
    static let challengeWindow: UInt64 = 600
    static let clockSkew: UInt64 = 60

    /// Whether a challenge of time `t` can still be confirmed.
    static func fresh(challenge t: UInt64, now: UInt64) -> Bool {
        t <= now + clockSkew && now < t + challengeWindow
    }

    /// The wait after bind attempt number `attempts` (from 0): the challenge may come late,
    /// so at least 5 minutes, then doubling up to an hour.
    static func bindDelay(attempts: Int) -> UInt64 {
        max(300, min(3600, 60 << UInt64(min(attempts, 6))))
    }

    /// The wait before sending an unacknowledged address again as a push: from a minute,
    /// doubling up to 6 hours.
    static func resendDelay(attempts: Int) -> UInt64 {
        min(6 * 3600, 60 << UInt64(min(attempts, 9)))
    }

    var attempts = 0
    var next: UInt64 = 0

    func due(_ now: UInt64) -> Bool { now >= next }

    /// Schedules the next try after one more attempt, or after `retryAfter` if the gateway
    /// asked for longer.
    mutating func tried(now: UInt64, delay: (Int) -> UInt64, retryAfter: UInt64? = nil) {
        next = now + max(delay(attempts), retryAfter ?? 0)
        attempts += 1
    }

    mutating func reset() { self = PushSchedule() }
}

/// This device's push side: the APNs registration and its binding at the gateway, the
/// device's push addresses for its hosts, and the sealed pushes exchanged with them
/// (docs/spec/04-transport.md#bindings, docs/spec/05-protocol.md#signaling-messages).
@MainActor
@Observable
final class PushService {
    enum Status: Equatable {
        /// The build names no gateway: pairing and connecting work on the local network only.
        case unconfigured
        case waitingForToken
        case notRegistered(String)
        case binding
        case bound(until: Date)
        case failed(String)
    }

    private(set) var status: Status
    private(set) var registration: PushRegistration

    /// The app's state; set by its owner.
    weak var model: AppModel?

    private let config: PushConfig
    private let gateway: GatewayClient?
    private let url: URL
    private var challenge: (c: Data, t: UInt64)?
    private var binds = PushSchedule()
    private var resends: [String: PushSchedule] = [:]
    private var replay = ReplayGuard()
    private var ticking: Task<Void, Never>?
    private var again = false
    private var timer: Task<Void, Never>?

    /// How often the steps run while the app is active.
    private static let interval: Duration = .seconds(300)

    init(config: PushConfig = .bundle, url: URL = URL.applicationSupportDirectory.appending(path: "push.json")) {
        self.config = config
        self.url = url
        gateway = config.gateway.flatMap { try? GatewayClient(base: $0) }
        var registration = (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(PushRegistration.self, from: $0) }
            ?? PushRegistration(env: config.env, topic: config.topic)
        // Another build (environment or bundle ID): its token and binding don't apply.
        if registration.env != config.env || registration.topic != config.topic {
            _ = registration.set(token: nil, env: config.env, topic: config.topic)
        }
        self.registration = registration
        status = gateway == nil ? .unconfigured : .waitingForToken
    }

    private func save() {
        do {
            let data = try JSONEncoder().encode(registration)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            // Read by pushes that arrive in the background, after the first unlock.
            try data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        } catch {
            Log.shared.add("cannot save the push registration: \(error)")
        }
    }

    // MARK: APNs registration

    func registered(token: Data) {
        let hex = token.map { String(format: "%02x", $0) }.joined()
        if registration.set(token: hex, env: config.env, topic: config.topic) {
            binds.reset()
            challenge = nil
            save()
            Log.shared.add("push: new APNs token")
        }
        tick()
    }

    func registrationFailed(_ error: any Error) {
        Log.shared.add("push: cannot register for remote notifications: \(error)")
        if gateway != nil { status = .notRegistered(error.localizedDescription) }
    }

    // MARK: Foreground

    func becameActive() {
        tick()
        timer?.cancel()
        timer = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: Self.interval)
                guard !Task.isCancelled else { return }
                self?.tick()
            }
        }
    }

    func enteredBackground() {
        timer?.cancel()
        timer = nil
    }

    // MARK: Steps

    /// Runs the steps (binding, then addresses), one run at a time; a call during a run
    /// makes it run once more. The task ends when no run is left.
    @discardableResult
    func tick() -> Task<Void, Never> {
        if let ticking {
            again = true
            return ticking
        }
        let task = Task {
            repeat {
                again = false
                await step()
            } while again
            ticking = nil
        }
        ticking = task
        return task
    }

    private func step() async {
        guard let gateway, let token = registration.token, let model, let keys = try? model.deviceKeys() else { return }
        await bind(gateway, token: token, keys: keys)
        await refreshAddresses(gateway, keys: keys, model: model)
    }

    private func bind(_ gateway: GatewayClient, token: String, keys: DeviceKeys) async {
        let now = unixNow()
        let owner = keys.signer.publicKey
        if let (c, t) = challenge {
            if PushSchedule.fresh(challenge: t, now: now) {
                do {
                    let binding = try await gateway.confirm(
                        token: token, app: PushRegistration.app, owner: keys.signer, t: t, c: c)
                    try registration.accept(binding: binding, owner: owner, now: unixNow())
                    challenge = nil
                    binds.reset()
                    save()
                    Log.shared.add("push: bound")
                } catch {
                    Log.shared.add("push: cannot confirm the binding: \(error)")
                    // A network failure may pass: the challenge is tried again while fresh.
                    if case .network? = error as? GatewayError {} else { challenge = nil }
                }
            } else {
                challenge = nil
            }
        }
        let current = registration.currentBinding(owner: owner, now: now)
        if let current { status = .bound(until: Date(timeIntervalSince1970: TimeInterval(current.body.expires))) }
        guard registration.needsBinding(owner: owner, now: now), binds.due(now) else { return }
        if current == nil { status = .binding }
        do {
            // A binding that is still valid is renewed under the owner's own budget.
            let renew = try current.map { try GatewayClient.renewal(of: $0.signed, t: now, signer: keys.signer) }
            try await gateway.bind(
                token: token, app: PushRegistration.app, owner: Base64URL.encode(owner.sec1), renew: renew)
            // The challenge comes as a quiet push; without one, ask again later.
            binds.tried(now: now, delay: PushSchedule.bindDelay)
        } catch {
            Log.shared.add("push: cannot ask for a binding: \(error)")
            binds.tried(now: now, delay: PushSchedule.bindDelay, retryAfter: (error as? GatewayError)?.retryAfter)
            if current == nil { status = .failed(String(describing: error)) }
        }
    }

    /// Issues this device's address for each host where needed, and gives the host the one
    /// it hasn't acknowledged: over the channel when there is one, otherwise as a quiet
    /// sealed `push.addresses`, with backoff.
    private func refreshAddresses(_ gateway: GatewayClient, keys: DeviceKeys, model: AppModel) async {
        let now = unixNow()
        let paired = Set(model.hosts.map(\.id))
        var changed = false
        for id in registration.issued.keys where !paired.contains(id) {
            if let key = try? KeyID(text: id) { registration.forget(host: key) }
            resends[id] = nil
            changed = true
        }
        for connection in model.hosts {
            let host = connection.host
            let issued: PushRegistration.Issued
            do {
                guard let (rec, fresh) = try registration.address(for: host.key, signer: keys.signer, now: now) else {
                    continue
                }
                if fresh {
                    changed = true
                    resends[connection.id] = nil
                }
                issued = rec
            } catch {
                Log.shared.add("push: cannot issue an address: \(error)")
                continue
            }
            guard issued.pending else { continue }
            switch connection.state {
            case .online:
                connection.offerAddress()
                continue
            case .connecting:
                // The channel will take it, or the next run pushes it.
                continue
            case .offline, .failed:
                break
            }
            var schedule = resends[connection.id] ?? PushSchedule()
            guard schedule.due(now) else { continue }
            let message = SignalMessage.pushAddresses([PushRegistration.app: issued.address], now: now)
            switch await send(message, to: connection, keys: keys, via: gateway) {
            case .sent, .gone:
                schedule.tried(now: now, delay: PushSchedule.resendDelay)
            case .later(let retryAfter):
                schedule.tried(now: now, delay: PushSchedule.resendDelay, retryAfter: retryAfter)
            case .noAddress:
                break
            }
            resends[connection.id] = schedule
        }
        if changed { save() }
    }

    /// The device's address for a host about to be paired, for the pairing request. A new
    /// one each time: the new enrollment at the host holds only what this request carries, so
    /// it stays pending until the host acknowledges it over a channel.
    func pairingAddresses(hostKey: P256.Signing.PublicKey, keys: DeviceKeys) -> [String: Signed] {
        let id = KeyID(publicKey: hostKey)
        registration.forget(host: id)
        resends[id.text] = nil
        guard gateway != nil else {
            save()
            return [:]
        }
        do {
            defer { save() }
            guard let (rec, _) = try registration.address(for: hostKey, signer: keys.signer, now: unixNow()) else {
                return [:]
            }
            return [PushRegistration.app: rec.address]
        } catch {
            Log.shared.add("push: cannot issue an address: \(error)")
            return [:]
        }
    }

    /// The device's address for a host while the host hasn't acknowledged it.
    func pendingAddress(for host: PairedHost) -> Signed? {
        guard let keys = try? model?.deviceKeys() else { return nil }
        return registration.pending(for: host.id, owner: keys.signer.publicKey, now: unixNow())?.address
    }

    /// The host acknowledged this device's addresses.
    func acknowledged(host: KeyID, _ acks: [(slot: String, gen: UInt64)]) {
        var changed = false
        for ack in acks where registration.acknowledged(host: host, slot: ack.slot, gen: ack.gen) { changed = true }
        if changed {
            resends[host.text] = nil
            save()
        }
    }

    func forget(host: KeyID) {
        registration.forget(host: host)
        resends[host.text] = nil
        save()
    }

    // MARK: Sealed pushes

    private enum Sent {
        case sent
        /// No usable address of the host's for this device.
        case noAddress
        /// The gateway answered `410`: the address isn't used again.
        case gone
        /// Try again later, not before `retryAfter` if given.
        case later(UInt64?)
    }

    /// Seals a signaling message to a host and pushes it through the gateway.
    private func send(_ message: Data, to connection: HostConnection, keys: DeviceKeys, via gateway: GatewayClient) async -> Sent {
        let body: PushBody
        do {
            body = try SealedPush.toHost(message, host: connection.host, keys: keys, urgent: false)
        } catch .noAddress {
            return .noAddress
        } catch {
            Log.shared.add("push: cannot seal for the Mac: \(error)")
            return .later(nil)
        }
        do {
            try await gateway.push(body)
            return .sent
        } catch .unregistered {
            Log.shared.add("push: the Mac's push address is no longer registered")
            connection.updateHost { $0.hostPushGone(sig: body.address.sig) }
            return .gone
        } catch {
            Log.shared.add("push: cannot push to the Mac: \(error)")
            return .later(error.retryAfter)
        }
    }

    // MARK: Received pushes

    /// Handles a remote notification: a bind challenge, or a sealed message from a host.
    func received(_ userInfo: [AnyHashable: Any]) async -> UIBackgroundFetchResult {
        switch PushPayload(userInfo) {
        case .bindChallenge(let c, let t)?:
            guard gateway != nil, registration.token != nil else { return .noData }
            challenge = (c, t)
            await tick().value
            return .newData
        case .sealed(let from, let sealed)?:
            return await receivedSealed(from: from, sealed)
        case nil:
            return .noData
        }
    }

    private func receivedSealed(from: String, _ sealed: Data) async -> UIBackgroundFetchResult {
        guard let model, let connection = model.host(from), let keys = try? model.deviceKeys() else { return .noData }
        let json: Data
        do {
            guard let box = try DeviceIdentity.boxKey() else { return .noData }
            json = try SealedPush.fromHost(sealed, host: connection.host, deviceID: keys.id, box: box)
        } catch {
            Log.shared.add("push: cannot open a push from the Mac: \(error)")
            return .failed
        }
        switch Signal.parse(json, now: unixNow(), replay: &replay) {
        case .hostAddress(let push, let discoveryKey)?:
            var update = AddressUpdate.ignored
            connection.updateHost { host in
                var changed = host.update(discoveryKey: discoveryKey)
                update = host.update(hostPush: push, device: keys.signer.publicKey)
                if case .new = update { changed = true }
                return changed
            }
            let gen: UInt64
            switch update {
            case .new(let g), .same(let g): gen = g
            case .ignored: return .noData
            }
            await acknowledge(gen: gen, to: connection, keys: keys)
            // A new address of the host's may let this device's own reach it now.
            await tick().value
            return .newData
        case .addressAck(let slot, let gen)?:
            acknowledged(host: connection.host.id, [(slot, gen)])
            return .newData
        case .other(let t)?:
            Log.shared.add("push: ignored \(t) from the Mac")
            return .noData
        case nil:
            return .noData
        }
    }

    /// Acknowledges the Mac app's address: over the channel, or as a sealed push.
    private func acknowledge(gen: UInt64, to connection: HostConnection, keys: DeviceKeys) async {
        if connection.state == .online, (try? await connection.send(.addressAck(slot: PairedHost.hostSlot, gen: gen))) != nil {
            return
        }
        guard let gateway else { return }
        let message = SignalMessage.addressAck(slot: PairedHost.hostSlot, gen: gen)
        _ = await send(message, to: connection, keys: keys, via: gateway)
    }

    // MARK: Display

    var summary: String {
        switch status {
        case .unconfigured: String(localized: "Not set up in this build")
        case .waitingForToken: String(localized: "Waiting for APNs")
        case .notRegistered(let why): String(localized: "Not registered (\(why))")
        case .binding: String(localized: "Registering")
        case .bound(let until): String(localized: "Registered until \(until.formatted(date: .abbreviated, time: .omitted))")
        case .failed(let why): String(localized: "Failed (\(why))")
        }
    }
}
