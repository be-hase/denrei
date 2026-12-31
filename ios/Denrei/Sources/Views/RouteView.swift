import SwiftUI
import UIKit

/// The way from this device to a Mac, drawn (docs/spec/07-ios-app.md#macs): what it goes over, and
/// through which Mac. A failed one has a cross where it failed, if that is known.
struct RouteView: View {
    let route: Route
    /// The Mac's name.
    let mac: String
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .caption2) private var column = 78.0

    private struct Stop: Identifiable {
        let id: Broke.Place
        let name: String
        let icon: String
    }

    private var stops: [Stop] {
        let pad = UIDevice.current.userInterfaceIdiom == .pad
        let device = Stop(id: .device, name: pad ? String(localized: "This iPad") : String(localized: "This iPhone"), icon: pad ? "ipad" : "iphone")
        let hub = route.hub.map { Stop(id: .hub, name: $0, icon: "laptopcomputer") }
        return [device, hub, Stop(id: .mac, name: mac, icon: "laptopcomputer")].compactMap(\.self)
    }

    var body: some View {
        // Names don't fit beside each other in large text.
        let down = typeSize >= (route.hub == nil ? .accessibility1 : .xxLarge)
        let layout = down ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6)) : AnyLayout(HStackLayout(alignment: .top, spacing: 0))
        layout {
            ForEach(stops) { stop in
                if stop.id != .device {
                    let leg: Broke.Place = stop.id == .mac && route.hub != nil ? .onward : .way
                    if down { downLeg(leg) } else { line(leg) }
                }
                if down {
                    HStack(spacing: 10) {
                        icon(stop).frame(width: Self.width)
                        Text(verbatim: stop.name)
                    }
                    .font(.caption)
                } else {
                    VStack(spacing: 5) {
                        icon(stop)
                        Text(verbatim: stop.name).font(.caption2).lineLimit(2).multilineTextAlignment(.center)
                            .foregroundStyle(.secondary)
                    }
                    .frame(width: column)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: down ? .leading : .center)
        // The name of the local network takes two lines beside a hub.
        .padding(.top, route.hub != nil && !down ? 8 : 0)
        .accessibilityElement()
        .accessibilityLabel(Text(verbatim: spoken))
    }

    // MARK: Drawing

    private static let height = 34.0
    /// Of the icons, one below the other.
    private static let width = 38.0

    private func icon(_ stop: Stop) -> some View {
        Image(systemName: stop.icon)
            .font(.system(size: 27, weight: .light))
            .foregroundStyle(tint(of: stop.id))
            .frame(height: Self.height)
            .overlay(alignment: .topTrailing) {
                if route.broke == stop.id { cross.offset(x: 8, y: -3) }
            }
    }

    /// The Mac in the accent color when it is reached, and grey what wasn't.
    private func tint(of stop: Broke.Place) -> AnyShapeStyle {
        if route.live { return stop == .mac ? AnyShapeStyle(.tint) : AnyShapeStyle(.primary) }
        let reached = stop == .device || stop == .hub && route.broke == .onward
        return reached ? AnyShapeStyle(.primary) : AnyShapeStyle(.tertiary)
    }

    /// Up to the hub, the way was there when it failed only from there on.
    private func works(_ leg: Broke.Place) -> Bool { route.live || leg == .way && route.broke == .onward }

    private func starts(_ leg: Broke.Place) -> Bool { leg == .way && route.broke == .start }
    private func breaks(_ leg: Broke.Place) -> Bool { route.broke == leg || starts(leg) }

    private func name(of leg: Broke.Place) -> String? {
        switch leg == .onward ? .local : route.over {
        case .local: String(localized: "Local Network")
        case .internet: String(localized: "Internet")
        case nil: nil
        }
    }

    private func line(_ leg: Broke.Place) -> some View {
        RouteLine().stroke(works(leg) ? AnyShapeStyle(.green) : AnyShapeStyle(.tertiary), style: stroke(leg))
            .frame(height: Self.height)
            .overlay(alignment: starts(leg) ? .leading : .center) { if breaks(leg) { cross } }
            .overlay(alignment: .bottom) {
                if let name = name(of: leg) {
                    // Above the line, and wider than it: the icons leave room at their sides.
                    Text(verbatim: name).font(.caption2).foregroundStyle(.secondary)
                        .multilineTextAlignment(.center).lineLimit(2).fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, -14)
                        .padding(.bottom, Self.height / 2 + (breaks(leg) && !starts(leg) ? 11 : 5))
                }
            }
    }

    private func downLeg(_ leg: Broke.Place) -> some View {
        HStack(spacing: 10) {
            RouteLine(down: true).stroke(works(leg) ? AnyShapeStyle(.green) : AnyShapeStyle(.tertiary), style: stroke(leg))
                .frame(width: Self.width)
                .frame(minHeight: 40)
                .overlay(alignment: starts(leg) ? .top : .center) { if breaks(leg) { cross } }
            Text(verbatim: name(of: leg) ?? " ").foregroundStyle(.secondary)
        }
        .font(.caption)
        // As high as the text: the line would take all there is.
        .fixedSize(horizontal: false, vertical: true)
    }

    private func stroke(_ leg: Broke.Place) -> StrokeStyle {
        StrokeStyle(lineWidth: 2.5, lineCap: works(leg) ? .round : .butt, dash: works(leg) ? [] : [5, 4])
    }

    private var cross: some View {
        Image(systemName: "xmark.circle.fill").font(.system(size: 17))
            .foregroundStyle(.white, .red)
    }

    // MARK: VoiceOver

    private var spoken: String {
        var said: [String] = []
        for stop in stops {
            if stop.id != .device {
                let leg: Broke.Place = stop.id == .mac && route.hub != nil ? .onward : .way
                if starts(leg) { said.append(String(localized: "Failed here")) }
                if let name = name(of: leg) { said.append(name) }
                if route.broke == leg { said.append(String(localized: "Failed here")) }
            }
            said.append(stop.name)
            if route.broke == stop.id { said.append(String(localized: "Failed here")) }
        }
        return said.joined(separator: ", ")
    }
}

private nonisolated struct RouteLine: Shape {
    var down = false

    func path(in rect: CGRect) -> Path {
        Path { p in
            p.move(to: down ? CGPoint(x: rect.midX, y: rect.minY) : CGPoint(x: rect.minX, y: rect.midY))
            p.addLine(to: down ? CGPoint(x: rect.midX, y: rect.maxY) : CGPoint(x: rect.maxX, y: rect.midY))
        }
    }
}
