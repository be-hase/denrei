import PhotosUI
import RCAKit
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
            Image(systemName: "photo.on.rectangle")
        }
        .disabled(full)
        .accessibilityLabel("Photos")
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            for item in items {
                // Counted at once, so that nothing is sent without it while it loads.
                guard let chip = draft.reserve() else { break }
                Task {
                    // The original file: its orientation and type are read when it is prepared.
                    if let data = try? await item.loadTransferable(type: Data.self) {
                        draft.prepare(data, into: chip)
                    } else {
                        draft.unreadable(chip)
                    }
                }
            }
        }
        if UIImagePickerController.isSourceTypeAvailable(.camera) {
            Button { camera = true } label: { Image(systemName: "camera") }
                .disabled(full)
                .accessibilityLabel("Camera")
                .fullScreenCover(isPresented: $camera) {
                    CameraPicker { photo in
                        guard let chip = draft.reserve() else { return }
                        Task {
                            // Written with its orientation, which preparing applies; off the
                            // main thread, as a full-size encode takes a while.
                            let data = await Task.detached(priority: .userInitiated) {
                                photo.jpegData(compressionQuality: 0.95)
                            }.value
                            if let data { draft.prepare(data, into: chip) } else { draft.unreadable(chip) }
                        }
                    }
                    .ignoresSafeArea()
                }
        }
        PasteButton(payloadType: ImageData.self) { images in
            Task { @MainActor in
                for image in images.prefix(draft.remaining) { draft.add(image.data) }
            }
        }
        .labelStyle(.iconOnly)
        .buttonBorderShape(.circle)
        .disabled(full)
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
                ForEach(draft.chips) { chip in
                    if case .failed(let reason) = chip.state {
                        Text(reason).font(.caption).foregroundStyle(.red)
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
            if !locked {
                Button(action: remove) {
                    Image(systemName: "xmark.circle.fill")
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, .black.opacity(0.6))
                }
                .offset(x: 6, y: -6)
                .accessibilityLabel("Remove image")
            }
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
            ImageViewer(attachment: attachment)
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

/// One image, full size and zoomable: from the cache, or fetched from the Mac.
struct ImageViewer: View {
    let attachment: Attachment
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
                    // The preview, until the full image is here.
                    if let thumb = attachment.thumb, let preview = UIImage(data: thumb) {
                        Image(uiImage: preview).resizable().scaledToFit().blur(radius: 4)
                    }
                    ProgressView().tint(.white)
                }
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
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
            let data = try await host.image(attachment.id)
            guard let full = UIImage(data: data) else {
                error = String(localized: "This image can't be read.")
                return
            }
            image = full
        } catch AttachmentTransfer.Failure.refused(code: "not_found", _) {
            error = String(localized: "The Mac no longer has this image.")
        } catch is ConnectionError {
            error = String(localized: "Not connected to the Mac.")
        } catch {
            self.error = String(describing: error)
        }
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
