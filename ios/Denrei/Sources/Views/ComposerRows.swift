import SwiftUI

/// What a composer's box has at its end: its field, and its buttons in a row under it, or all of
/// them in one line while there is nothing to write. The views are the same ones either way, so
/// the field keeps the keyboard and a held mic sees its release while the box changes.
struct ComposerRows: Layout {
    /// Whether the box is one line: until its field is tapped, with nothing in it.
    let oneLine: Bool
    var spacing: CGFloat = 4

    enum Part: LayoutValueKey {
        case field
        /// A line of its own between the field and the buttons.
        case line
        case lead
        /// Has the room between the buttons.
        case middle
        case mic
        case action

        nonisolated static let defaultValue: Part? = nil
    }

    private struct Rows {
        var frames: [(index: Int, frame: CGRect)] = []
        var height: CGFloat = 0
    }

    private func rows(_ subviews: Subviews, width: CGFloat) -> Rows {
        var rows = Rows()
        func indices(_ part: Part) -> [Int] { subviews.indices.filter { subviews[$0][Part.self] == part } }
        let wide = ProposedViewSize(width: width, height: nil)
        if !oneLine {
            for index in indices(.field) + indices(.line) {
                let height = subviews[index].sizeThatFits(wide).height
                rows.frames.append((index, CGRect(x: 0, y: rows.height, width: width, height: height)))
                rows.height += height + spacing
            }
        }
        let lead = indices(.lead), trail = indices(.mic) + indices(.action)
        let between = oneLine ? indices(.field) : indices(.middle)
        var sizes: [Int: CGSize] = [:]
        for index in lead + trail { sizes[index] = subviews[index].sizeThatFits(.unspecified) }
        let left = max(0, width - sizes.values.reduce(0) { $0 + $1.width + 2 })
        for index in between {
            let height = subviews[index].sizeThatFits(ProposedViewSize(width: left, height: nil)).height
            sizes[index] = CGSize(width: left, height: height)
        }
        let height = sizes.values.map(\.height).max() ?? 0
        var x: CGFloat = 0
        for index in lead {
            rows.frames.append((index, frame(sizes[index]!, x: x, top: rows.height, height: height)))
            x += sizes[index]!.width + 2
        }
        for index in between { rows.frames.append((index, frame(sizes[index]!, x: x, top: rows.height, height: height))) }
        x = width
        for index in trail.reversed() {
            x -= sizes[index]!.width
            rows.frames.append((index, frame(sizes[index]!, x: x, top: rows.height, height: height)))
            x -= 2
        }
        rows.height += height
        return rows
    }

    private func frame(_ size: CGSize, x: CGFloat, top: CGFloat, height: CGFloat) -> CGRect {
        CGRect(x: x, y: top + (height - size.height) / 2, width: size.width, height: size.height)
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache _: inout ()) -> CGSize {
        let width = proposal.replacingUnspecifiedDimensions(by: CGSize(width: 320, height: 0)).width
        return CGSize(width: width, height: rows(subviews, width: width).height)
    }

    func placeSubviews(in bounds: CGRect, proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) {
        for (index, frame) in rows(subviews, width: bounds.width).frames {
            subviews[index].place(at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                                  proposal: ProposedViewSize(frame.size))
        }
    }
}

extension View {
    /// Its place in a composer's `ComposerRows`. The buttons are quiet but for Send.
    @ViewBuilder func composerPart(_ part: ComposerRows.Part) -> some View {
        switch part {
        case .field, .line: layoutValue(key: ComposerRows.Part.self, value: part)
        default: font(.title3).foregroundStyle(.secondary).layoutValue(key: ComposerRows.Part.self, value: part)
        }
    }
}
