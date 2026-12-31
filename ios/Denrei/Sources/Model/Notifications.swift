import CryptoKit
import DenreiKit
import Foundation
import UIKit
import UserNotifications

/// What the build has for notifications: the gateway's key, which this device's push token is
/// sealed to, and where the token is good. `nil` without a key: the app has none then.
struct NotifyBuild {
    let gateway: P256.KeyAgreement.PublicKey
    let app: String
    let environment: PushToken.Environment

    /// From the bundle (Config/Base.xcconfig).
    static let current: NotifyBuild? = {
        func info(_ key: String) -> String { Bundle.main.object(forInfoDictionaryKey: key) as? String ?? "" }
        let key = info("DenreiNotifyKey")
        guard !key.isEmpty, let app = Bundle.main.bundleIdentifier,
              let environment = PushToken.Environment(rawValue: info("DenreiNotifyEnvironment"))
        else { return nil }
        do throws(DenreiError) {
            return NotifyBuild(gateway: try NotifyAddress.gatewayKey(key), app: app, environment: environment)
        } catch {
            Log.shared.add("the gateway's notification key isn't valid: \(error)")
            return nil
        }
    }()
}

/// The system's side of notifications, as a test stands in for it.
@MainActor
protocol NotifySystem {
    func permission() async -> Notifications.Permission
    /// Shows the system's question. Whether the user allowed notifications.
    func ask() async -> Bool
    /// Asks the system for the push token, which comes to `Notifications.registered(_:)`.
    func register()
    /// The notifications in Notification Center, with their ids.
    func delivered() async -> [(id: String, payload: NotifyPayload)]
    func remove(_ ids: [String])
}

/// Notifications from the paired Macs (docs/spec/07-ios-app.md#notifications): what the user
/// wants of each, telling the Macs, and what a tap on one opens.
@MainActor
@Observable
final class Notifications {
    enum Permission { case notAsked, denied, allowed }

    /// Whether this build has notifications.
    var available: Bool { build != nil }
    /// What the system lets the app do; `nil` before it was looked at.
    private(set) var permission: Permission?
    /// The system has no push token to give (no network to Apple, say): it said so, or says
    /// nothing. The app asks again when it comes to the foreground.
    private(set) var tokenFailed = false

    /// The app's state, which holds the Macs.
    @ObservationIgnored weak var model: AppModel?
    /// What the user chose, for all Macs.
    private var chosen: Set<NotifyGroup>?
    @ObservationIgnored private let settings: Settings
    @ObservationIgnored private let build: NotifyBuild?
    @ObservationIgnored private let system: any NotifySystem
    @ObservationIgnored private let load: () throws -> NotifyKeys?
    @ObservationIgnored private let store: (NotifyKeys) throws -> Void
    @ObservationIgnored private var token: Data?
    /// How long the system may take for the token before the page says that it doesn't come.
    @ObservationIgnored private let patience: Duration
    /// What the extension has, as last stored.
    @ObservationIgnored private var keys: NotifyKeys?
    @ObservationIgnored private var loaded = false

    /// The session on the screen, unlocked and in the foreground.
    @ObservationIgnored private var shown: OpenTarget?

    /// What a Mac is told, but for when.
    private struct Plan: Equatable {
        var on: [NotifyGroup]
        var token: Data
        var enrollment: Int64
        var hubs: [NotifyHub]
    }

    /// What each Mac was told on its channel.
    @ObservationIgnored private var told: [String: Plan] = [:]
    /// Macs that never answered what they were told last: they may have taken it or not.
    private var unsure: Set<String> = []
    @ObservationIgnored private var telling: Set<String> = []
    /// Macs whose channel is new since what is being told was made.
    @ObservationIgnored private var anew: Set<String> = []

    init(
        build: NotifyBuild? = .current, system: any NotifySystem = PhoneNotifications(),
        load: @escaping () throws -> NotifyKeys? = NotifyKeys.load, store: @escaping (NotifyKeys) throws -> Void = { try $0.save() },
        patience: Duration = .seconds(10), settings: Settings = .shared
    ) {
        self.settings = settings
        chosen = settings.notifyOn
        self.build = build
        self.system = system
        self.load = load
        self.store = store
        self.patience = patience
    }

    // MARK: What the user wants

    /// The groups that are on, for every Mac: all, until the user turns one off. Where they were
    /// chosen for each Mac, one that is on for any.
    var on: Set<NotifyGroup> {
        if let chosen { return chosen }
        guard let hosts = model?.hosts, !hosts.isEmpty else { return Set(NotifyGroup.allCases) }
        return hosts.reduce(into: []) { $0.formUnion($1.host.notifyOn) }
    }

    /// Each Mac has what is on, one just paired too.
    private func share() {
        guard let hosts = model?.hosts, !hosts.isEmpty else { return }
        let on = on
        if chosen == nil { choose(on) }
        for host in hosts { host.setNotify(on: on) }
    }

    private func choose(_ on: Set<NotifyGroup>) {
        chosen = on
        settings.notifyOn = on
    }

    /// Whether to show the system's question: a Mac is there that can notify this device, the user
    /// didn't turn its notifications off, and wasn't asked yet.
    var toAsk: Bool {
        available && permission == .notAsked
            && !on.isEmpty && model?.hosts.contains { $0.host.notifies == true } == true
    }

    /// Shows the system's question, if it is time to.
    func askIfNew() async {
        guard toAsk else { return }
        permission = await system.ask() ? .allowed : .denied
        registerIfWanted()
        changed()
    }

    /// Turns a group on or off, for every Mac. One turned on asks the system's question if nothing did
    /// before; when the user doesn't allow notifications, it stays off.
    func set(_ group: NotifyGroup, on: Bool) async {
        guard available else { return }
        if on {
            await look()
            // Without a Mac that can notify, the question waits for one (`toAsk`).
            if permission == .notAsked, model?.hosts.contains(where: { $0.host.notifies == true }) == true {
                permission = await system.ask() ? .allowed : .denied
            }
            guard permission != .denied else { return }
        }
        choose(on ? self.on.union([group]) : self.on.subtracting([group]))
        if on, permission == .allowed { register() }
        changed()
    }

    /// The Mac doesn't know yet what the user wants of it now.
    func waits(for host: HostConnection) -> Bool {
        guard available, permission != nil, host.host.notifies != false else { return false }
        return unsure.contains(host.id) || Set(wanted) != host.host.notifyTold
    }

    /// What a Mac is to tell: nothing while the system shows nothing.
    private var wanted: [NotifyGroup] { permission == .allowed ? on.inOrder : [] }

    // MARK: Telling the Macs

    /// The app came to the foreground: the user may have changed the permission in Settings.
    func becameActive() {
        // Without notifications there may still be some from an earlier build, and their key.
        guard available else { return changed() }
        Task {
            await look()
            registerIfWanted()
            changed()
        }
    }

    /// At every start, as the token may have changed, and for the first Mac.
    private func registerIfWanted() {
        guard permission == .allowed, token == nil, !on.isEmpty, model?.hosts.isEmpty == false
        else { return }
        register()
    }

    /// Asks for the push token. Without a connection to Apple the system may not answer at all.
    private func register() {
        system.register()
        guard token == nil else { return }
        Task {
            try? await Task.sleep(for: patience)
            if token == nil { tokenFailed = true }
        }
    }

    private func look() async {
        let now = await system.permission()
        if now != permission { permission = now }
    }

    /// The system gave the push token.
    func registered(_ token: Data) {
        tokenFailed = false
        guard token != self.token else { return }
        self.token = token
        changed()
    }

    func notRegistered(_ error: any Error) {
        Log.shared.add("no push token: \(error)")
        // One from before stays good.
        tokenFailed = token == nil
    }

    /// The Macs, what the user wants of them, the lock or the token changed: the extension and
    /// the Macs get what is new to them.
    func changed() {
        if available { share() }
        // Also in a build without notifications: the extension may still get some.
        keep()
        guard available, let model else { return }
        for host in model.hosts { tell(host) }
    }

    /// The channel to `host` caught up (`fresh`), or goes on after a break.
    func connected(to host: HostConnection, fresh: Bool) {
        guard available else { return }
        if fresh {
            told[host.id] = nil
            if telling.contains(host.id) { anew.insert(host.id) }
            registerIfWanted()
        }
        tell(host)
    }

    private func plan(for host: HostConnection) -> Plan? {
        guard host.caughtUp, host.host.notifies == true, permission != nil, let model else { return nil }
        let on = wanted
        guard !on.isEmpty else { return Plan(on: [], token: Data(), enrollment: 0, hubs: []) }
        // Without a token yet, or a key that the extension has too, there is nowhere to send:
        // told once there is.
        guard let token, keys != nil, let enrollment = host.host.enrollment else { return nil }
        return Plan(
            on: on, token: token, enrollment: enrollment,
            hubs: HubLink.notifying(for: host.host, among: model.hosts.map(\.host)))
    }

    /// Tells `host`, unless it knows. One command at a time, so the last one says what holds.
    private func tell(_ host: HostConnection) {
        guard !telling.contains(host.id), let plan = plan(for: host), told[host.id] != plan else { return }
        telling.insert(host.id)
        Task {
            var done = false
            do {
                try await host.send(.notifySet(try await make(plan, for: host)))
                done = true
            } catch {
                Log.shared.add("host \(host.id.prefix(6)): not told of notifications: \(error)")
            }
            telling.remove(host.id)
            let again = anew.remove(host.id) != nil
            // Gone meanwhile, or paired again, which made another connection of it.
            guard let now = model?.host(host.id) else { return }
            if done, !again, now === host {
                told[host.id] = plan
                unsure.remove(host.id)
                host.toldNotify(Set(plan.on))
            } else {
                // The Mac may have taken it all the same: what it knows isn't known.
                told[host.id] = nil
                unsure.insert(host.id)
                // The same again waits for the next channel.
                if !again, now === host, self.plan(for: now) == plan { return }
            }
            tell(now)
        }
    }

    private func make(_ plan: Plan, for host: HostConnection) async throws -> NotifySet {
        guard !plan.on.isEmpty else { return .off }
        guard let build, let keys, let signer = try model?.deviceKeys().signer else { throw CancellationError() }
        let key = try P256.KeyAgreement.PrivateKey(rawRepresentation: keys.key).publicKey
        let push = PushToken(token: plan.token, app: build.app, environment: build.environment)
        let (gateway, hostKey) = (build.gateway, host.host.key)
        // The signing key may be in the Secure Enclave, which takes a moment.
        return try await Task.detached {
            try NotifyAddress.set(
                plan.on, host: hostKey, enrollment: plan.enrollment, push: push, key: key, gateway: gateway,
                hubs: plan.hubs, signer: signer)
        }.value
    }

    // MARK: What the extension has

    /// Stores what the notification extension needs, when it changed. The key pair is made when
    /// the first Mac is to notify this device, and stays: a notification may be on its way.
    private func keep() {
        guard let model else { return }
        if !loaded {
            do { keys = try load() } catch {
                // Not taken for none, or a new key would replace it.
                Log.shared.add("cannot read the notification key: \(error)")
                return
            }
            loaded = true
        }
        guard keys != nil || available && !on.isEmpty && !model.hosts.isEmpty else { return }
        do {
            let key = try keys.map { try P256.KeyAgreement.PrivateKey(rawRepresentation: $0.key) } ?? .init()
            var hosts: [String: NotifyKeys.Host] = [:]
            let on = on.inOrder
            for host in model.hosts.map(\.host) {
                guard let enrollment = host.enrollment else { continue }
                hosts[host.id.text] = .init(key: host.key.sec1, name: host.shownName, enrollment: enrollment, on: on)
            }
            let new = NotifyKeys(device: try model.deviceKeys().id, key: key, locked: Settings.shared.appLock, hosts: hosts)
            guard new != keys else { return }
            try store(new)
            keys = new
        } catch {
            Log.shared.add("cannot store the notification key: \(error)")
        }
    }

    // MARK: Those that arrived

    /// Whether one that arrives while the app is in the foreground shows: not for the session on
    /// the screen.
    func shows(_ payload: NotifyPayload?) -> Bool {
        guard let shown, let payload else { return true }
        return target(of: payload) != shown
    }

    /// The user tapped one: its session opens, if a paired Mac made it.
    func tapped(_ payload: NotifyPayload?) {
        if !loaded { keep() }
        guard let payload, let target = target(of: payload) else { return }
        model?.open(host: target.host, session: target.session)
    }

    /// The session `payload` is about, as its Mac says inside.
    private func target(of payload: NotifyPayload) -> OpenTarget? {
        guard let content = try? keys?.open(payload), content.enrollment == model?.host(payload.host)?.host.enrollment
        else { return nil }
        return OpenTarget(host: payload.host, session: content.session)
    }

    /// A session is on the screen: its notifications go.
    func opened(host: String, session: String) {
        let target = OpenTarget(host: host, session: session)
        shown = target
        remove { self.target(of: $0) == target }
    }

    /// It left the screen.
    func closed(host: String, session: String) {
        if shown == OpenTarget(host: host, session: session) { shown = nil }
    }

    /// The Mac isn't paired any more: its notifications go.
    func forgot(host: String) {
        told[host] = nil
        unsure.remove(host)
        remove { $0.host == host }
    }

    private func remove(_ which: @escaping (NotifyPayload) -> Bool) {
        Task {
            let ids = await system.delivered().filter { which($0.payload) }.map(\.id)
            if !ids.isEmpty { system.remove(ids) }
        }
    }
}

/// The iPhone's.
struct PhoneNotifications: NotifySystem {
    private var center: UNUserNotificationCenter { .current() }

    func permission() async -> Notifications.Permission {
        switch await center.notificationSettings().authorizationStatus {
        case .notDetermined: .notAsked
        case .denied: .denied
        default: .allowed
        }
    }

    func ask() async -> Bool { (try? await center.requestAuthorization(options: [.alert, .sound])) ?? false }

    func register() { UIApplication.shared.registerForRemoteNotifications() }

    func delivered() async -> [(id: String, payload: NotifyPayload)] {
        await Self.payloads()
    }

    /// Off the main actor, where the system's objects stay.
    @concurrent private nonisolated static func payloads() async -> [(id: String, payload: NotifyPayload)] {
        await UNUserNotificationCenter.current().deliveredNotifications().compactMap { note in
            NotifyPayload(note.request.content.userInfo).map { (note.request.identifier, $0) }
        }
    }

    func remove(_ ids: [String]) { center.removeDeliveredNotifications(withIdentifiers: ids) }
}
