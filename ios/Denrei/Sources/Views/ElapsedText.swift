import DenreiKit
import SwiftUI

/// How long ago `date` was, in one unit ("15 min"), kept up to date each minute.
struct ElapsedText: View {
    let date: Date

    init(since date: Date) { self.date = date }

    var body: some View {
        // Each tick is a whole number of minutes after `date`, when the text changes.
        TimelineView(.periodic(from: date, by: 60)) { context in
            let elapsed = Elapsed(since: date, now: max(context.date, .now))
            Text(elapsed.text).accessibilityLabel(elapsed.spoken)
        }
    }
}
