import DenreiKit
import SwiftUI

@main
struct DenreiApp: App {
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var lock: AppLock
    private let cover: SwitcherCover
    @Environment(\.scenePhase) private var scenePhase

    init() {
        let lock = AppLock()
        _lock = State(initialValue: lock)
        cover = SwitcherCover(lock: lock)
    }

    private var asksAboutNotifications: Bool {
        #if DEBUG
        if Demo.current != nil { return false }
        #endif
        return scenePhase == .active && !lock.locked && delegate.model.notifications.toAsk
    }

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
            // The system's question about notifications, once the user sees the app.
            .task(id: asksAboutNotifications) {
                if asksAboutNotifications { await delegate.model.notifications.askIfNew() }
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
            .onOpenURL { url in
                if url.scheme == "denrei", url.host() == "pair" {
                    delegate.model.pendingLink = url.absoluteString
                } else if let target = SessionLinks.target(in: url) {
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
                break
            @unknown default:
                break
            }
        }
    }
}
