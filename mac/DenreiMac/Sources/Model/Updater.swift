import AppKit
import Observation
import Sparkle
import os

/// In-app updates with Sparkle, in a build given an appcast and its public key (`SUFeedURL` and
/// `SUPublicEDKey`, from `DENREI_SPARKLE_FEED_URL` and `DENREI_SPARKLE_PUBLIC_KEY`). A build
/// without them, such as a Debug build or one made by someone else, starts no updater, and the
/// menu shows no update items.
///
/// An update replaces the whole app. Sparkle asks the app to quit, which stops the daemon as any
/// quit does (`AppDelegate.applicationShouldTerminate`), and the new app starts its own daemon.
/// Before that, `mayRelaunch` is asked: something may still run for a device.
@Observable final class Updater: NSObject, SPUStandardUserDriverDelegate, SPUUpdaterDelegate {
    /// Whether this build updates itself.
    let isAvailable: Bool
    /// Whether a check can start now (not while one runs).
    private(set) var canCheck = false
    /// Sparkle's automatic checks, once a day; on by default (`SUEnableAutomaticChecks`).
    private(set) var checksAutomatically = false
    /// The version of an update a scheduled check found and left for the menu to show, rather
    /// than open a window over what the user is doing.
    private(set) var waitingVersion: String?

    @ObservationIgnored private var controller: SPUStandardUpdaterController?
    @ObservationIgnored private var observations: [NSKeyValueObservation] = []
    @ObservationIgnored private let log = Logger(subsystem: BuildInfo.bundleID, category: "updates")

    /// Whether the app may quit now for the update. Refused, the update is installed as the app
    /// next quits.
    @ObservationIgnored var mayRelaunch: () async -> Bool = { true }

    override init() {
        isAvailable = Self.configured(Bundle.main)
        super.init()
    }

    /// Both keys are set and not empty: the build was given a feed and a key.
    static func configured(_ bundle: Bundle) -> Bool {
        let feed = bundle.object(forInfoDictionaryKey: "SUFeedURL") as? String ?? ""
        let key = bundle.object(forInfoDictionaryKey: "SUPublicEDKey") as? String ?? ""
        return !feed.isEmpty && !key.isEmpty
    }

    /// Starts the updater, in a build that has one.
    func start() {
        guard isAvailable, controller == nil else { return }
        let controller = SPUStandardUpdaterController(
            startingUpdater: false, updaterDelegate: self, userDriverDelegate: self)
        self.controller = controller
        let updater = controller.updater
        // Never the system profile, whatever the preferences say, before the first check.
        updater.sendsSystemProfile = false
        controller.startUpdater()
        canCheck = updater.canCheckForUpdates
        checksAutomatically = updater.automaticallyChecksForUpdates
        observations = [
            updater.observe(\.canCheckForUpdates, options: [.new]) { [weak self] updater, _ in
                MainActor.assumeIsolated { self?.canCheck = updater.canCheckForUpdates }
            },
            updater.observe(\.automaticallyChecksForUpdates, options: [.new]) { [weak self] updater, _ in
                MainActor.assumeIsolated { self?.checksAutomatically = updater.automaticallyChecksForUpdates }
            },
        ]
        log.info("updater started")
    }

    /// "Check for Updates…", and the menu's item for an update that is waiting.
    func checkNow() {
        guard let controller else { return }
        NSApp.activate()
        controller.checkForUpdates(nil)
    }

    func setChecksAutomatically(_ on: Bool) {
        controller?.updater.automaticallyChecksForUpdates = on
        checksAutomatically = controller?.updater.automaticallyChecksForUpdates ?? false
    }

    // MARK: SPUUpdaterDelegate

    func updater(
        _ updater: SPUUpdater, shouldPostponeRelaunchForUpdate item: SUAppcastItem,
        untilInvokingBlock installHandler: @escaping () -> Void
    ) -> Bool {
        Task { if await mayRelaunch() { installHandler() } }
        return true
    }

    // MARK: SPUStandardUserDriverDelegate

    // A menu bar app has no window of its own to show an update beside. An update that a scheduled
    // check finds while the user is busy elsewhere waits in the menu; Sparkle shows it at once only
    // when it may take the focus (just after the app started).
    var supportsGentleScheduledUpdateReminders: Bool { true }

    func standardUserDriverShouldHandleShowingScheduledUpdate(
        _ update: SUAppcastItem, andInImmediateFocus immediateFocus: Bool
    ) -> Bool {
        immediateFocus
    }

    func standardUserDriverWillHandleShowingUpdate(
        _ handleShowingUpdate: Bool, forUpdate update: SUAppcastItem, state: SPUUserUpdateState
    ) {
        if !handleShowingUpdate {
            waitingVersion = update.displayVersionString
        }
    }

    func standardUserDriverDidReceiveUserAttention(forUpdate update: SUAppcastItem) {
        waitingVersion = nil
    }

    func standardUserDriverWillFinishUpdateSession() {
        waitingVersion = nil
    }
}
