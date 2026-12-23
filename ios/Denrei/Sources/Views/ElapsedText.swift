import DenreiKit
import SwiftUI

/// How long ago `date` was, in one unit ("15 min", or with `ago` "15 minutes ago"), kept up to
/// date each minute.
struct ElapsedText: View {
    let date: Date
    let ago: Bool

    init(since date: Date, ago: Bool = false) {
        self.date = date
        self.ago = ago
    }

    var body: some View {
        // Each tick is a whole number of minutes after `date`, when the text changes.
        TimelineView(.periodic(from: date, by: 60)) { context in
            let elapsed = Elapsed(since: date, now: max(context.date, .now))
            Text(ago ? elapsed.spoken : elapsed.text).accessibilityLabel(elapsed.spoken)
        }
    }
}
