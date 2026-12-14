import SwiftUI

@main
struct RCAApp: App {
    @State private var model = AppModel()
    @State private var lock = AppLock()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            ZStack {
                HostsView()
                if lock.locked {
                    LockedView(lock: lock)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(.background)
                }
            }
            .environment(model)
            .environment(lock)
            .onAppear {
                #if DEBUG
                // For trying pairing in the simulator: a link from the launch environment.
                if let link = ProcessInfo.processInfo.environment["RCA_PAIR_LINK"] {
                    model.pendingLink = link
                }
                #endif
            }
            .onOpenURL { url in
                if url.scheme == "rca", url.host() == "pair" {
                    model.pendingLink = url.absoluteString
                }
            }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active:
                lock.willEnterForeground()
                model.becameActive()
            case .background:
                lock.didEnterBackground()
                model.enteredBackground()
            default:
                break
            }
        }
    }
}
