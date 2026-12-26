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

/// Photos, Camera and Paste, for the images of an instruction.
struct ImageSourceButtons: View {
    let draft: ImageDraft
    @State private var picked: [PhotosPickerItem] = []
    @State private var camera = false

    var body: some View {
        let full = draft.remaining == 0
        PhotosPicker(selection: $picked, maxSelectionCount: max(1, draft.remaining), matching: .images,
                     photoLibrary: .shared()) {
            Image(systemName: "photo.on.rectangle").iconButtonSize()
        }
        .disabled(full)
        .accessibilityLabel("Photos")
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            for item in items {
                // Counted at once, so that nothing is sent without it while it loads.
                let chip = draft.reserve()
                // The original file: its orientation and type are read when it is prepared.
                draft.prepare(into: chip) { try? await item.loadTransferable(type: Data.self) }
            }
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
            Button("Photos", systemImage: "photo.on.rectangle") { picking = true }
                .disabled(full)
            if UIImagePickerController.isSourceTypeAvailable(.camera) {
                Button("Camera", systemImage: "camera") { camera = true }
                    .disabled(full)
            }
            if full {
                Text("Up to \(AttachmentTransfer.maxPerMessage) images")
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
                      matching: .images, photoLibrary: .shared())
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            for item in items {
                // Counted at once, so that nothing is sent without it while it loads.
                let chip = draft.reserve()
                // The original file: its orientation and type are read when it is prepared.
                draft.prepare(into: chip) { try? await item.loadTransferable(type: Data.self) }
            }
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

/// The images of an instruction before it is sent: removable, with how each is doing.
struct ImageChipsView: View {
    let draft: ImageDraft
    var locked = false

    var body: some View {
        if !draft.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(draft.chips) { chip in
                            ChipView(chip: chip, locked: locked) { draft.remove(chip) }
                        }
                    }
                    .padding(.top, 6)
                }
                if draft.tooMany {
                    Text("An instruction takes up to \(AttachmentTransfer.maxPerMessage) images. Remove some to send it.")
                        .font(.caption).foregroundStyle(Color.badText)
                }
                ForEach(draft.chips) { chip in
                    if case .failed(let reason) = chip.state {
                        Text(reason).font(.caption).foregroundStyle(Color.badText)
                    }
                }
            }
        }
    }
}

private struct ChipView: View {
    let chip: ImageChip
    let locked: Bool
    let remove: () -> Void

    var body: some View {
        ZStack(alignment: .topTrailing) {
            Group {
                if let preview = chip.preview {
                    Image(uiImage: preview).resizable().scaledToFill()
                } else {
                    Color.secondary.opacity(0.15)
                }
            }
            .frame(width: 64, height: 64)
            .clipShape(RoundedRectangle(cornerRadius: 10))
            .overlay { overlay }
            .accessibilityElement(children: .ignore)
            .accessibilityAddTraits(.isImage)
            .accessibilityLabel("Image to send")
            .accessibilityValue(state)
            if !locked {
                Button(action: remove) {
                    Image(systemName: "xmark.circle.fill")
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, .black.opacity(0.6))
                        .offset(x: 6, y: -6)
                        // Larger to touch than to see: the corner of the chip.
                        .frame(width: 44, height: 44, alignment: .topTrailing)
                        .contentShape(Rectangle())
                }
                // The chip doesn't grow, so neither does this: it would cover the image.
                .dynamicTypeSize(...DynamicTypeSize.xLarge)
                .accessibilityLabel("Remove image")
            }
        }
    }

    /// How the image is doing, for VoiceOver.
    private var state: String {
        switch chip.state {
        case .preparing: String(localized: "Getting ready")
        case let .uploading(received, total):
            String(localized: "Uploading, \((Double(received) / Double(max(total, 1))).formatted(.percent.precision(.fractionLength(0))))")
        case .failed(let why): String(localized: "Failed: \(why)")
        case .ready, .uploaded: String(localized: "Ready")
        }
    }

    @ViewBuilder
    private var overlay: some View {
        switch chip.state {
        case .preparing:
            ProgressView()
        case let .uploading(received, total):
            ProgressView(value: Double(received), total: Double(max(total, 1)))
                .progressViewStyle(.circular)
                .padding(16)
                .background(.ultraThinMaterial, in: Circle())
        case .failed:
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow)
        case .ready, .uploaded:
            EmptyView()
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

/// Images in the timeline: the daemon's preview at once; opened, the full image.
struct AttachmentThumbnails: View {
    let attachments: [Attachment]
    @State private var viewing: Attachment?

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(attachments) { attachment in
                    Button { viewing = attachment } label: {
                        AttachmentThumbnail(attachment: attachment)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Image, \(attachment.width) by \(attachment.height)")
                }
            }
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
        .fullScreenCover(item: $viewing) { attachment in
            ImageViewer(preview: attachment.thumb.flatMap(UIImage.init(data:))) { try await $0.image(attachment.id) }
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
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }
}

/// One image, full size and zoomable, as `fetch` gets it (from the cache, or the Mac).
struct ImageViewer: View {
    /// Shown until the full image is here.
    var preview: UIImage?
    let fetch: (HostConnection) async throws -> Data
    @Environment(HostConnection.self) private var host
    @Environment(AppLock.self) private var lock
    @Environment(\.dismiss) private var dismiss
    @State private var image: UIImage?
    @State private var error: String?

    var body: some View {
        NavigationStack {
            ZStack {
                Color.black.ignoresSafeArea()
                if let image {
                    ZoomableImage(image: image).ignoresSafeArea()
                } else if let error {
                    ContentUnavailableView("Couldn't open the image", systemImage: "photo", description: Text(error))
                } else {
                    if let preview {
                        Image(uiImage: preview).resizable().scaledToFit().blur(radius: 4)
                    }
                    ProgressView().tint(.white)
                }
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(role: .close) { dismiss() }
                }
            }
            .toolbarBackground(.hidden, for: .navigationBar)
        }
        .task { await load() }
        .onChange(of: lock.locked) { _, locked in
            if locked { dismiss() }
        }
    }

    private func load() async {
        do {
            let data = try await fetch(host)
            guard let full = await Self.decoded(data) else {
                error = String(localized: "This image can't be read.")
                return
            }
            image = full
        } catch AttachmentTransfer.Failure.refused(code: "not_found", _) {
            error = String(localized: "The Mac no longer has this image.")
        } catch is ConnectionError {
            error = String(localized: "Not connected to the Mac.")
        } catch {
            self.error = error.userText
        }
    }
}

extension ImageViewer {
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

    func makeUIView(context: Context) -> UIScrollView {
        let scroll = UIScrollView()
        scroll.delegate = context.coordinator
        scroll.minimumZoomScale = 1
        scroll.maximumZoomScale = 6
        scroll.showsVerticalScrollIndicator = false
        scroll.showsHorizontalScrollIndicator = false
        let view = UIImageView(image: image)
        view.contentMode = .scaleAspectFit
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

    func updateUIView(_ scroll: UIScrollView, context: Context) {}

    func makeCoordinator() -> Coordinator { Coordinator() }

    final class Coordinator: NSObject, UIScrollViewDelegate {
        weak var view: UIView?

        func viewForZooming(in scrollView: UIScrollView) -> UIView? { view }

        @objc func doubleTapped(_ tap: UITapGestureRecognizer) {
            guard let scroll = tap.view as? UIScrollView else { return }
            scroll.setZoomScale(scroll.zoomScale > 1 ? 1 : 3, animated: true)
        }
    }
}
