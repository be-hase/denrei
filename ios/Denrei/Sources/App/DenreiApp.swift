import SwiftUI

@main
struct DenreiApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var lock = AppLock()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            ZStack {
                Group {
                    #if DEBUG
                    if Demo.current == .pairing { DemoPairing() } else { HostsView() }
                    #else
                    HostsView()
                    #endif
                }
                // Covered by the lock screen: VoiceOver doesn't reach it either.
                .accessibilityHidden(lock.locked)
                .allowsHitTesting(!lock.locked)
                if lock.locked {
                    LockedView(lock: lock)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(.background)
                }
            }
            .environment(delegate.model)
            .environment(lock)
            .onAppear {
                #if DEBUG
                // For trying pairing in the simulator: a link from the launch environment.
                if let link = ProcessInfo.processInfo.environment["DENREI_PAIR_LINK"] {
                    delegate.model.pendingLink = link
                }
                #endif
            }
            .onChange(of: lock.locked, initial: true) { _, locked in
                // Behind the lock screen, events aren't seen.
                delegate.model.setLocked(locked)
            }
            .onOpenURL { url in
                if url.scheme == "denrei", url.host() == "pair" {
                    delegate.model.pendingLink = url.absoluteString
                } else if let activity = LiveActivityLinks.activity(in: url),
                          let target = delegate.model.liveActivities.target(of: activity) {
                    delegate.model.open(host: target.host, session: target.session)
                } else if let target = LiveActivityLinks.session(in: url) {
                    delegate.model.open(host: target.host, session: target.session)
                }
            }
        }
        .onChange(of: scenePhase) { _, phase in
            #if DEBUG
            if Demo.current != nil { return }
            #endif
            switch phase {
            case .active:
                lock.willEnterForeground()
                delegate.model.becameActive()
            case .background:
                lock.didEnterBackground()
                delegate.model.enteredBackground()
            case .inactive:
                // Covered (a system alert, Control Center): events aren't seen meanwhile.
                delegate.model.becameInactive()
            @unknown default:
                break
            }
        }
    }
}
