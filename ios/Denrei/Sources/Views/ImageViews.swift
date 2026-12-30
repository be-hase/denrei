import AVKit
import DenreiKit
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// Image data from the pasteboard or a drop: any image type (prepared before upload).
struct ImageData: Transferable {
    var data: Data

    static var transferRepresentation: some TransferRepresentation {
        DataRepresentation(importedContentType: .image) { ImageData(data: $0) }
    }
}

/// A video picked in Photos: a copy of its file, which the app removes.
private struct VideoFile: Transferable {
    var url: URL

    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(importedContentType: .movie) { received in
            let own = FileManager.default.temporaryDirectory
                .appending(path: "picked-\(UUID().uuidString).\(received.file.pathExtension)")
            try FileManager.default.copyItem(at: received.file, to: own)
            return VideoFile(url: own)
        }
    }
}

private extension ImageDraft {
    /// Adds what was picked in Photos. `videoBytes`: the most the Mac takes of a video.
    func add(_ items: [PhotosPickerItem], videoBytes: Int?) {
        for item in items {
            // Counted at once, so that nothing is sent without it while it loads.
            let chip = reserve()
            let types = item.supportedContentTypes
            // A Live Photo is both, and goes as an image.
            if let videoBytes, types.contains(where: { $0.conforms(to: .movie) }), !types.contains(where: { $0.conforms(to: .image) }) {
                prepareVideo(into: chip, limit: videoBytes) { try? await item.loadTransferable(type: VideoFile.self)?.url }
            } else {
                // The original file: its orientation and type are read when it is prepared.
                prepare(into: chip) { try? await item.loadTransferable(type: Data.self) }
            }
        }
    }

    /// What Photos offers: videos too, where the Mac takes them.
    static func offered(_ videoBytes: Int?) -> PHPickerFilter {
        videoBytes == nil ? .images : .any(of: [.images, .videos])
    }
}

/// Photos, Camera and Paste, for the images of an instruction.
struct ImageSourceButtons: View {
    let draft: ImageDraft
    /// The most the Mac takes of a video; nil: images only.
    let videoBytes: Int?
    @State private var picked: [PhotosPickerItem] = []
    @State private var camera = false

    var body: some View {
        let full = draft.remaining == 0
        PhotosPicker(selection: $picked, maxSelectionCount: max(1, draft.remaining),
                     matching: ImageDraft.offered(videoBytes),
                     photoLibrary: .shared()) {
            Image(systemName: "photo.on.rectangle").iconButtonSize()
        }
        .disabled(full)
        .accessibilityLabel(videoBytes == nil ? "Photos" : "Photos and Videos")
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            draft.add(items, videoBytes: videoBytes)
        }
        if UIImagePickerController.isSourceTypeAvailable(.camera) {
            Button { camera = true } label: { Image(systemName: "camera").iconButtonSize() }
                .disabled(full)
                .accessibilityLabel("Camera")
                .fullScreenCover(isPresented: $camera) {
                    CameraPicker { photo in
                        let chip = draft.reserve()
                        // Written with its orientation, which preparing applies; off the main
                        // thread, as a full-size encode takes a while.
                        draft.prepare(into: chip) { photo.jpegData(compressionQuality: 0.95) }
                    }
                    .ignoresSafeArea()
                }
        }
        PasteButton(payloadType: ImageData.self) { images in
            Task { @MainActor in
                for image in images { draft.add(image.data) }
            }
        }
        .labelStyle(.iconOnly)
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        .buttonBorderShape(.circle)
        .disabled(full)
    }
}

/// The composer's +: a menu with Commands, Photos and Camera.
struct ImageAddMenu: View {
    let draft: ImageDraft
    /// The most the Mac takes of a video; nil: images only.
    let videoBytes: Int?
    /// Starts a slash command (`/` in the field), when the composer offers it.
    var commands: (() -> Void)? = nil
    @State private var picking = false
    @State private var picked: [PhotosPickerItem] = []
    @State private var camera = false

    var body: some View {
        let full = draft.remaining == 0
        Menu {
            if let commands {
                Button("Commands", systemImage: "slash.circle", action: commands)
            }
            Button(videoBytes == nil ? "Photos" : "Photos and Videos", systemImage: "photo.on.rectangle") { picking = true }
                .disabled(full)
            if UIImagePickerController.isSourceTypeAvailable(.camera) {
                Button("Camera", systemImage: "camera") { camera = true }
                    .disabled(full)
            }
            if full {
                if videoBytes == nil {
                    Text("Up to \(AttachmentTransfer.maxPerMessage) images")
                } else {
                    Text("Up to \(AttachmentTransfer.maxPerMessage) images and videos")
                }
            }
        } label: {
            // A plain glyph: only Send is a filled circle in the row.
            Image(systemName: "plus")
                .font(.title3)
                .foregroundStyle(.secondary)
                .frame(width: 32, height: 32)
                .iconButtonSize()
        }
        .accessibilityLabel("Add")
        .photosPicker(isPresented: $picking, selection: $picked, maxSelectionCount: max(1, draft.remaining),
                      matching: ImageDraft.offered(videoBytes), photoLibrary: .shared())
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            draft.add(items, videoBytes: videoBytes)
        }
        .fullScreenCover(isPresented: $camera) {
            CameraPicker { photo in
                let chip = draft.reserve()
                draft.prepare(into: chip) { photo.jpegData(compressionQuality: 0.95) }
            }
            .ignoresSafeArea()
        }
    }
}

/// Paste, shown only while the pasteboard holds an image: a `PasteButton`, so no paste
/// permission prompt. Whether it holds one is asked without reading it.
struct PasteImageChip: View {
    let draft: ImageDraft
    @State private var available = UIPasteboard.general.hasImages
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        Group {
            if available, draft.remaining > 0 {
                PasteButton(payloadType: ImageData.self) { images in
                    Task { @MainActor in
                        for image in images { draft.add(image.data) }
                    }
                }
                .labelStyle(.titleAndIcon)
                .buttonBorderShape(.capsule)
                .controlSize(.small)
                .dynamicTypeSize(...DynamicTypeSize.accessibility1)
                .fixedSize()
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: UIPasteboard.changedNotification)) { _ in
            available = UIPasteboard.general.hasImages
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { available = UIPasteboard.general.hasImages }
        }
        .onAppear { available = UIPasteboard.general.hasImages }
    }
}

extension View {
    /// At least as large as a finger needs, and no larger than lets the row of them fit at
    /// the largest text sizes.
    nonisolated func iconButtonSize() -> some View {
        dynamicTypeSize(...DynamicTypeSize.accessibility1)
            .frame(minWidth: 44, minHeight: 44)
            .contentShape(Rectangle())
    }
}

/// The images and video of an instruction before it is sent: removable, with how each is doing.
struct ImageChipsView: View {
    let draft: ImageDraft
    var locked = false
    @State private var viewing: ImageChip?
    @Namespace private var thumbnails

    var body: some View {
        if !draft.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(draft.chips) { chip in
                            ChipView(chip: chip, locked: locked, thumbnails: thumbnails, view: { viewing = chip }, remove: { draft.remove(chip) })
                        }
                    }
                    .padding(.top, 6)
                }
                .fullScreenCover(item: $viewing, onDismiss: ImageChip.forgetViewed) { chip in
                    ImageViewer(images: draft.chips.filter(\.usable).map(\.viewed), first: chip.id.uuidString, sources: thumbnails)
                }
                if draft.tooMany {
                    Group {
                        if draft.hasVideo {
                            Text("An instruction takes up to \(AttachmentTransfer.maxPerMessage) images and videos. Remove some to send it.")
                        } else {
                            Text("An instruction takes up to \(AttachmentTransfer.maxPerMessage) images. Remove some to send it.")
                        }
                    }
                    .font(.caption).foregroundStyle(Color.badText)
                }
                if draft.tooManyVideos {
                    Text("An instruction takes one video. Remove the others to send it.")
                        .font(.caption).foregroundStyle(Color.badText)
                }
                ForEach(draft.chips) { chip in
                    if case .failed(let reason) = chip.state {
                        Text(reason.text).font(.caption).foregroundStyle(Color.badText)
                    }
                }
            }
        }
    }
}

private struct ChipView: View {
    let chip: ImageChip
    let locked: Bool
    let thumbnails: Namespace.ID
    let view: () -> Void
    let remove: () -> Void

    var body: some View {
        ZStack(alignment: .topTrailing) {
            Button(action: view) { picture }
                .buttonStyle(.plain)
                .disabled(!chip.usable)
                // On the picture alone: it cuts off what is outside, and the cross is a little.
                .matchedTransitionSource(id: chip.id.uuidString, in: thumbnails)
                .accessibilityLabel(chip.video ? "Video to send" : "Image to send")
                .accessibilityValue(state)
            if !locked {
                Button(action: remove) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.title3)
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, .black.opacity(0.6))
                        // Larger to touch than to see, but only at the corner: the rest opens the image.
                        .frame(width: 32, height: 32, alignment: .topTrailing)
                        .contentShape(Rectangle())
                }
                .offset(x: 6, y: -6)
                // The chip doesn't grow, so neither does this: it would cover the image.
                .dynamicTypeSize(...DynamicTypeSize.xLarge)
                .accessibilityLabel(chip.video ? "Remove video" : "Remove image")
            }
        }
    }

    private var picture: some View {
        Group {
            if let preview = chip.preview {
                Image(uiImage: preview).resizable().scaledToFill()
            } else {
                Color.secondary.opacity(0.15)
            }
        }
        .frame(width: 64, height: 64)
        .overlay { overlay }
        .overlay(alignment: .bottom) { if let seconds = chip.seconds { VideoLength(seconds: seconds) } }
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .contentShape(RoundedRectangle(cornerRadius: 10))
    }

    /// How the image is doing, for VoiceOver.
    private var state: String {
        switch chip.state {
        case .preparing: String(localized: "Getting ready")
        case let .uploading(received, total):
            String(localized: "Uploading, \((Double(received) / Double(max(total, 1))).formatted(.percent.precision(.fractionLength(0))))")
        case .failed(let why): String(localized: "Failed: \(why.text)")
        case .ready, .uploaded: String(localized: "Ready")
        }
    }

    @ViewBuilder
    private var overlay: some View {
        switch chip.state {
        case .preparing:
            Underway(done: nil)
        case let .uploading(received, total):
            Underway(done: Double(received) / Double(max(total, 1)))
        case .failed:
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red)
                .padding(8)
                .background(Color(.systemBackground), in: Circle())
        case .ready, .uploaded:
            EmptyView()
        }
    }
}

/// Marks a video, with how long it is, at the foot of its picture.
struct VideoLength: View {
    let seconds: Int

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: "play.fill").imageScale(.small)
            Spacer(minLength: 0)
            Text(verbatim: "\(seconds / 60):" + String(format: "%02d", seconds % 60)).monospacedDigit()
        }
        .font(.caption2.weight(.semibold)).foregroundStyle(.white)
        // The picture doesn't grow, so neither does this.
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .padding(.horizontal, 6).padding(.top, 14).padding(.bottom, 4)
        .background(LinearGradient(colors: [.clear, .black.opacity(0.75)], startPoint: .top, endPoint: .bottom))
    }
}

private extension Attachment {
    /// What it is, for VoiceOver.
    var name: String {
        guard let seconds else { return String(localized: "Image, \(width) by \(height)") }
        let length = Duration.seconds(seconds).formatted(.units(allowed: [.minutes, .seconds], width: .wide))
        return String(localized: "Video, \(length)")
    }

    var viewed: ViewedImage {
        let id = id
        var viewed = ViewedImage(id: id, name: name, preview: thumb) { try await $0.image(id) }
        if seconds != nil { viewed.video = { try await $0.video(id, progress: $1) } }
        return viewed
    }
}

private extension ImageChip {
    /// What it will be sent as.
    var viewed: ViewedImage {
        var viewed = ViewedImage(
            id: id.uuidString,
            name: video ? String(localized: "Video to send") : String(localized: "Image to send"),
            preview: preview?.jpegData(compressionQuality: 0.8)
        ) { try await self.data(from: $0) }
        if video { viewed.video = { try await self.file(from: $0, progress: $1) } }
        return viewed
    }

    /// As it is here, or as the Mac has it.
    private func data(from host: HostConnection) async throws -> Data {
        if let prepared { return prepared.data }
        return try await host.image(uploadedID ?? "")
    }

    /// A player plays a file.
    private func file(from host: HostConnection, progress: @escaping @Sendable (Double) -> Void) async throws -> URL {
        guard let data = prepared?.data else { return try await host.video(uploadedID ?? "", progress: progress) }
        let file = Self.viewedFiles.appending(path: UUID().uuidString + ".mp4")
        do {
            try await Task.detached {
                try FileManager.default.createDirectory(at: Self.viewedFiles, withIntermediateDirectories: true)
                try data.write(to: file)
            }.value
            try Task.checkCancellation()
        } catch {
            // Closed meanwhile, or no room: a part of it, or all, may be written.
            try? FileManager.default.removeItem(at: file)
            throw error
        }
        return file
    }

    nonisolated static var viewedFiles: URL { FileManager.default.temporaryDirectory.appending(path: "viewed", directoryHint: .isDirectory) }

    static func forgetViewed() { try? FileManager.default.removeItem(at: viewedFiles) }
}

/// Over a picture that is being prepared, or uploaded: `done` of it, 0 to 1.
struct Underway: View {
    let done: Double?

    var body: some View {
        ZStack {
            Color.black.opacity(0.4)
            if let done {
                Circle().stroke(.white.opacity(0.35), lineWidth: 3)
                    .overlay { Circle().trim(to: done).stroke(.white, style: .init(lineWidth: 3, lineCap: .round)).rotationEffect(.degrees(-90)) }
                    .frame(width: 24, height: 24)
                    .animation(.linear(duration: 0.2), value: done)
            } else {
                ProgressView().tint(.white)
            }
        }
    }
}

/// The camera, for a photo to send.
struct CameraPicker: UIViewControllerRepresentable {
    let taken: (UIImage) -> Void
    @Environment(\.dismiss) private var dismiss

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ controller: UIImagePickerController, context: Context) {}

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let parent: CameraPicker
        init(_ parent: CameraPicker) { self.parent = parent }

        func imagePickerController(
            _ picker: UIImagePickerController, didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
        ) {
            if let image = info[.originalImage] as? UIImage { parent.taken(image) }
            parent.dismiss()
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
            parent.dismiss()
        }
    }
}

/// Images and videos in the timeline: the daemon's preview at once; opened, the full image.
struct AttachmentThumbnails: View {
    let attachments: [Attachment]
    @State private var viewing: Attachment?
    @Namespace private var thumbnails

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(attachments) { attachment in
                    Button { viewing = attachment } label: {
                        AttachmentThumbnail(attachment: attachment)
                    }
                    .buttonStyle(.plain)
                    .matchedTransitionSource(id: attachment.id, in: thumbnails)
                    .accessibilityLabel(Text(verbatim: attachment.name))
                }
            }
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
        .fullScreenCover(item: $viewing) { attachment in
            ImageViewer(images: attachments.map(\.viewed), first: attachment.id, sources: thumbnails)
        }
    }
}

private struct AttachmentThumbnail: View {
    let attachment: Attachment

    var body: some View {
        Group {
            if let thumb = attachment.thumb, let image = UIImage(data: thumb) {
                Image(uiImage: image).resizable().scaledToFill()
            } else {
                ZStack {
                    Color.secondary.opacity(0.15)
                    Image(systemName: "photo").foregroundStyle(.secondary)
                }
            }
        }
        .frame(width: 96, height: 96)
        .overlay(alignment: .bottom) { if let seconds = attachment.seconds { VideoLength(seconds: seconds) } }
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }
}

/// An image to open, as `fetch` gets it (from the cache, or the Mac), or a video.
struct ViewedImage: Identifiable {
    let id: String
    let name: String
    /// Shown until the full image is here.
    var preview: Data?
    /// A video, as the file to play; it says how much of it is here, 0 to 1.
    var video: ((HostConnection, @escaping @Sendable (Double) -> Void) async throws -> URL)?
    let fetch: (HostConnection) async throws -> Data
}

/// Images and videos on the whole screen, one at a time: a swipe to the side goes to the next, one down closes.
struct ImageViewer: View {
    let images: [ViewedImage]
    /// Where each image was opened from, by its id: the one shown goes back there.
    let sources: Namespace.ID
    @Environment(AppLock.self) private var lock
    @Environment(\.dismiss) private var dismiss
    @State private var shown: String

    init(images: [ViewedImage], first: String, sources: Namespace.ID) {
        self.images = images
        self.sources = sources
        _shown = State(initialValue: first)
    }

    private var index: Int { images.firstIndex { $0.id == shown } ?? 0 }

    var body: some View {
        NavigationStack {
            TabView(selection: $shown) {
                ForEach(Array(images.enumerated()), id: \.element.id) { at, image in
                    Group {
                        if image.video != nil {
                            VideoPage(video: image, current: at == index)
                        } else {
                            ImagePage(image: image, current: at == index, near: abs(at - index) <= 1)
                        }
                    }
                    .ignoresSafeArea()
                    .tag(image.id)
                }
            }
            .tabViewStyle(.page(indexDisplayMode: .never))
            .ignoresSafeArea()
            .background(Color.black.ignoresSafeArea())
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(role: .close) { dismiss() }
                }
                if images.count > 1 {
                    ToolbarItem(placement: .principal) {
                        Text(verbatim: "\(index + 1) / \(images.count)")
                            .font(.subheadline.weight(.medium)).monospacedDigit()
                            .padding(.horizontal, 12).padding(.vertical, 6)
                            .glassEffect()
                    }
                }
            }
            .toolbarBackground(.hidden, for: .navigationBar)
        }
        // The system's own: it brings the swipe down that closes.
        .navigationTransition(.zoom(sourceID: shown, in: sources))
        .onChange(of: lock.locked) { _, locked in
            if locked { dismiss() }
        }
    }
}

/// One video, played with the system's controls once all of it is here.
private struct VideoPage: View {
    let video: ViewedImage
    let current: Bool
    @Environment(HostConnection.self) private var host
    @State private var player: AVPlayer?
    @State private var here = 0.0
    @State private var error: String?

    var body: some View {
        ZStack {
            Color.black
            if let player {
                VideoPlayer(player: player).accessibilityLabel(Text(verbatim: video.name))
            } else if let error {
                ContentUnavailableView("Couldn't open the video", systemImage: "video", description: Text(error))
            } else {
                if let preview = video.preview.flatMap(UIImage.init(data:)) {
                    Image(uiImage: preview).resizable().scaledToFit().blur(radius: 4)
                }
                ProgressView(value: here).progressViewStyle(.circular).tint(.white)
            }
        }
        .environment(\.colorScheme, .dark)
        // Fetched when it is shown, not before: it may be large.
        .task(id: current) {
            if current { await load() } else { player?.pause() }
        }
        .onDisappear { player?.pause() }
    }

    private func load() async {
        if let player { return player.play() }
        error = nil
        do {
            guard let file = try await video.video?(host, { part in Task { @MainActor in here = part } }) else { return }
            guard !Task.isCancelled else { return }
            let player = AVPlayer(playerItem: AVPlayerItem(asset: VideoPreparation.asset(file)))
            self.player = player
            player.play()
        } catch {
            guard !Task.isCancelled else { return }
            self.error = error.words(for: .image).text
        }
    }
}

/// One image, full size and zoomable.
private struct ImagePage: View {
    let image: ViewedImage
    let current: Bool
    /// Whether it is the one shown or next to it: only these are held in memory.
    let near: Bool
    @Environment(HostConnection.self) private var host
    @State private var full: UIImage?
    @State private var error: String?

    var body: some View {
        ZStack {
            Color.black
            if let full {
                ZoomableImage(image: full, name: image.name, current: current)
            } else if let error {
                ContentUnavailableView("Couldn't open the image", systemImage: "photo", description: Text(error))
            } else {
                if let preview = image.preview.flatMap(UIImage.init(data:)) {
                    Image(uiImage: preview).resizable().scaledToFit().blur(radius: 4)
                }
                ProgressView().tint(.white)
            }
        }
        .task(id: near) {
            if near { await load() } else { full = nil }
        }
    }

    private func load() async {
        guard full == nil else { return }
        error = nil
        do {
            let data = try await image.fetch(host)
            let decoded = await Self.decoded(data)
            guard !Task.isCancelled else { return }
            full = decoded
            if decoded == nil { error = String(localized: "This image can't be read.") }
        } catch {
            guard !Task.isCancelled else { return }
            self.error = error.words(for: .image).text
        }
    }
}

extension ImagePage {
    /// The image, no larger than a screen can use: one of the Mac's own may be of any size.
    private nonisolated static func decoded(_ data: Data) async -> UIImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 8192,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary).map { UIImage(cgImage: $0) }
    }
}

/// Pinch and double tap to zoom.
private struct ZoomableImage: UIViewRepresentable {
    let image: UIImage
    let name: String
    /// Whether it is the one shown: swiped away, it goes back to its whole size.
    let current: Bool

    func makeUIView(context: Context) -> UIScrollView {
        let scroll = ZoomScrollView()
        scroll.picture = image.size
        scroll.delegate = context.coordinator
        scroll.minimumZoomScale = 1
        scroll.maximumZoomScale = 6
        scroll.contentInsetAdjustmentBehavior = .never
        scroll.showsVerticalScrollIndicator = false
        scroll.showsHorizontalScrollIndicator = false
        let view = UIImageView(image: image)
        view.contentMode = .scaleAspectFit
        view.isAccessibilityElement = true
        view.accessibilityTraits = .image
        view.accessibilityLabel = name
        view.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(view)
        NSLayoutConstraint.activate([
            view.widthAnchor.constraint(equalTo: scroll.frameLayoutGuide.widthAnchor),
            view.heightAnchor.constraint(equalTo: scroll.frameLayoutGuide.heightAnchor),
            view.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor),
            view.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor),
            view.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            view.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
        ])
        context.coordinator.view = view
        let tap = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.doubleTapped(_:)))
        tap.numberOfTapsRequired = 2
        scroll.addGestureRecognizer(tap)
        return scroll
    }

    func updateUIView(_ scroll: UIScrollView, context: Context) {
        if !current { scroll.setZoomScale(1, animated: false) }
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    final class Coordinator: NSObject, UIScrollViewDelegate {
        weak var view: UIView?

        func viewForZooming(in scrollView: UIScrollView) -> UIView? { view }

        func scrollViewDidZoom(_ scrollView: UIScrollView) { (scrollView as? ZoomScrollView)?.keepToPicture() }

        @objc func doubleTapped(_ tap: UITapGestureRecognizer) {
            guard let scroll = tap.view as? UIScrollView else { return }
            scroll.setZoomScale(scroll.zoomScale > 1 ? 1 : 3, animated: true)
        }
    }
}

/// Scrolls over the picture only, not over the empty room beside it that zooming enlarges too.
final class ZoomScrollView: UIScrollView {
    var picture = CGSize.zero

    override func layoutSubviews() {
        super.layoutSubviews()
        keepToPicture()
    }

    func keepToPicture() {
        guard picture.width > 0, picture.height > 0, bounds.width > 0, bounds.height > 0 else { return }
        let fit = min(bounds.width / picture.width, bounds.height / picture.height)
        // A side the picture doesn't fill stays in the middle.
        func inset(_ room: CGFloat, _ side: CGFloat) -> CGFloat {
            -min((room - side * fit) / 2 * zoomScale, room * (zoomScale - 1) / 2)
        }
        let x = inset(bounds.width, picture.width), y = inset(bounds.height, picture.height)
        let insets = UIEdgeInsets(top: y, left: x, bottom: y, right: x)
        if contentInset != insets { contentInset = insets }
    }
}
