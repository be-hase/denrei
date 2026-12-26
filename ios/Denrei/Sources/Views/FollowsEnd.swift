import SwiftUI

/// Whether a scroll view goes on to its end as it grows: while the reader is near it. Scrolled up
/// to read what came before, it stays where it is, until the reader comes back.
struct EndFollower: Equatable {
    /// Where the scroll view is, in points of what it shows.
    struct Place: Equatable {
        /// How far down its top edge is.
        var top: CGFloat
        /// How much there is below its bottom edge.
        var below: CGFloat
        /// How much there is in all.
        var height: CGFloat
    }

    /// This close to the end is at it.
    static let near: CGFloat = 80

    private(set) var follows = true

    /// More at the end isn't the reader's doing: only a move up is, with nothing gone from what is
    /// shown.
    mutating func moved(from old: Place, to new: Place) {
        if new.below <= Self.near {
            follows = true
        } else if new.top < old.top, new.height >= old.height {
            follows = false
        }
    }

    /// Taken back to the end, on the way there from now on.
    mutating func returned() { follows = true }

    /// Let go of by the reader, who may have stopped it on its way to the end.
    mutating func rested(at place: Place) { follows = place.below <= Self.near }
}

extension EndFollower.Place {
    init(_ geometry: ScrollGeometry) {
        let visible = geometry.visibleRect
        self.init(top: visible.minY, below: geometry.contentSize.height - visible.maxY, height: geometry.contentSize.height)
    }
}

/// Scrolls to `end` as `shown` changes, while the reader is near it (`EndFollower`), and wherever
/// they are for what they did here themselves (`own`, by what was shown before and is now).
struct FollowsEnd<Shown: Equatable>: ViewModifier {
    let shown: Shown
    let end: String
    let proxy: ScrollViewProxy
    /// Shows a button that goes to the end while it isn't followed.
    var button = false
    let own: (_ before: Shown, _ now: Shown) -> Bool
    @State private var follower = EndFollower()

    func body(content: Content) -> some View {
        content
            .overlay(alignment: .bottom) {
                if button, !follower.follows {
                    ToEndButton {
                        follower.returned()
                        withAnimation { proxy.scrollTo(end, anchor: .bottom) }
                    }
                    .transition(.opacity)
                }
            }
            .animation(.easeOut(duration: 0.15), value: follower.follows)
            .onScrollGeometryChange(for: EndFollower.Place.self) { EndFollower.Place($0) } action: { old, new in
                var next = follower
                next.moved(from: old, to: new)
                // Not at every point scrolled.
                if next != follower { follower = next }
            }
            .onScrollPhaseChange { old, new, context in
                guard new == .idle, old != .animating else { return }
                follower.rested(at: EndFollower.Place(context.geometry))
            }
            .onChange(of: shown) { before, now in
                guard follower.follows || own(before, now) else { return }
                withAnimation { proxy.scrollTo(end, anchor: .bottom) }
            }
    }
}

/// Over the end of a scroll view, for one tap to what came last.
private struct ToEndButton: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "arrow.down")
                .font(.body.weight(.medium))
                .frame(width: 40, height: 40)
                .glassEffect(.regular.interactive(), in: .circle)
                .frame(width: 44, height: 44)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .padding(.bottom, 8)
        .accessibilityLabel("Go to the End")
    }
}

/// Which rows of a long list there are: its last ones, all laid out, and more before them as the reader
/// gets near the first (`LaysOutEarlier`).
///
/// A lazy stack guesses at the heights of the rows it hasn't made. Each guess differs from the one
/// before by many screens, and what is on the screen moves with it.
@MainActor @Observable final class LaidOutEnd {
    /// Enough to fill any screen, also with rows of one line.
    static let least = 40
    /// More than these at the end of the list, and the first ones go again.
    static let most = 300
    /// So many more at a time.
    static let more = 20

    /// The rows as last laid out, and where they started.
    @ObservationIgnored private var ids: [String] = []
    @ObservationIgnored private(set) var start = 0
    /// The reader is at the end: what goes or comes above isn't seen.
    @ObservationIgnored var atEnd = true
    @ObservationIgnored fileprivate weak var scroll: UIScrollView?
    @ObservationIgnored private var extending = false
    private var extended = 0

    /// The index in `ids` where it starts: it stays at the same row as more come. `folded`: where a row
    /// is that isn't in `ids` any more, as it is now part of another.
    func start(of ids: [String], folded: (String) -> Int? = { _ in nil }) -> Int {
        _ = extended
        // Its row, or the next one that is still there: a row goes when what it waited for came.
        var index: Int?
        for id in self.ids[start...] where index == nil { index = ids.lastIndex(of: id) ?? folded(id) }
        self.ids = ids
        // A reader further up keeps what they read.
        if let index, !atEnd || ids.count - index <= Self.most && (index == 0 || ids.count - index >= Self.least) {
            start = index
        } else {
            start = max(0, ids.count - Self.least)
        }
        return start
    }

    /// Starts further up.
    func extend() {
        start = max(0, start - Self.more)
        extended += 1
    }

    /// Starts further up, with what is on the screen where it was.
    func extendInPlace() {
        guard !extending else { return }
        extending = true
        // Not while SwiftUI lays out.
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            extending = false
            guard let scroll, let window = scroll.window else { return }
            // SwiftUI brings its views up to date as it is asked to lay out.
            func layOut() {
                for view in sequence(first: scroll as UIView, next: { $0.superview }) { view.setNeedsLayout() }
                window.layoutIfNeeded()
            }
            // What else changed is laid out first, so that the difference is these rows alone. The offset
            // is moved before a frame shows them, and by itself, which doesn't stop a flick.
            layOut()
            guard start > 0 else { return }
            let below = scroll.contentSize.height - scroll.contentOffset.y
            extend()
            layOut()
            scroll.contentOffset.y = scroll.contentSize.height - below
        }
    }

    /// At its end again, if it is to be there: by the offset, as rows may be on their way above.
    fileprivate func returnToEnd() {
        DispatchQueue.main.async { [weak self] in
            guard let self, atEnd, let scroll, !scroll.isTracking, !scroll.isDecelerating else { return }
            let end = scroll.contentSize.height + scroll.adjustedContentInset.bottom - scroll.bounds.height
            scroll.contentOffset.y = max(-scroll.adjustedContentInset.top, end)
        }
    }
}

/// Lays out more of a list before its first row as the reader gets near that. On the scroll view, whose
/// content has a `ScrollViewFinder` behind it.
struct LaysOutEarlier: ViewModifier {
    let laidOut: LaidOutEnd

    private struct Near: Equatable {
        var top: Bool
        var end: Bool
        /// In steps, looked at again at each: the rows that came may not have been enough.
        var step: Int
    }

    func body(content: Content) -> some View {
        content.onScrollGeometryChange(for: Near.self) {
            let place = EndFollower.Place($0)
            return Near(top: place.top < 2 * $0.containerSize.height, end: place.below <= EndFollower.near, step: Int(place.top / 100))
        } action: { _, now in
            laidOut.atEnd = now.end
            if now.top, laidOut.start > 0 { laidOut.extendInPlace() }
        }
        // The bar above it comes as it is opened, and moves it up from its end by as much.
        .onScrollGeometryChange(for: CGFloat.self) { $0.contentInsets.top } action: { _, _ in laidOut.returnToEnd() }
    }
}

/// Tells `laidOut` the scroll view it is in.
struct ScrollViewFinder: UIViewRepresentable {
    let laidOut: LaidOutEnd

    final class Finder: UIView {
        var laidOut: LaidOutEnd?

        override func didMoveToWindow() {
            super.didMoveToWindow()
            guard window != nil else { return }
            laidOut?.scroll = sequence(first: self as UIView, next: \.superview).lazy.compactMap { $0 as? UIScrollView }.first
        }
    }

    func makeUIView(context: Context) -> Finder {
        let view = Finder()
        view.isUserInteractionEnabled = false
        view.laidOut = laidOut
        return view
    }

    func updateUIView(_ view: Finder, context: Context) {}
}
