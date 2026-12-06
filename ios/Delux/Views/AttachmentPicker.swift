import AVFoundation
import CoreTransferable
import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

struct AttachmentPicker: View {
    let selection: AttachmentSelection
    let controller: TerminalSessionController

    var body: some View {
        switch selection.source {
        case .photos:
            PhotoAttachmentPicker(selection: selection, controller: controller)
        case .camera:
            CameraAttachmentPicker(selection: selection, controller: controller)
        case .files:
            FileAttachmentPicker(selection: selection, controller: controller)
                .ignoresSafeArea()
        }
    }
}

private struct TransferredPhoto: Transferable {
    let file: StagedAttachment

    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(importedContentType: .image) { received in
            TransferredPhoto(file: try StagedAttachment.copy(from: received.file))
        }
    }
}

private struct PhotoAttachmentPicker: View {
    let selection: AttachmentSelection
    let controller: TerminalSessionController
    @State private var item: PhotosPickerItem?
    @State private var presented = false

    var body: some View {
        VStack(spacing: 20) {
            Text("Attach a photo").font(.headline)
            Button("Choose Photo") { presented = true }
                .buttonStyle(.borderedProminent)
            Button("Cancel", role: .cancel) { controller.cancelAttachment(selection) }
        }
        .photosPicker(isPresented: $presented, selection: $item, matching: .images,
                      preferredItemEncoding: .compatible)
        .onAppear { presented = true }
        .onChange(of: item) { _, item in
            guard let item else { return }
            controller.prepareAttachment(selection) {
                guard let photo = try await item.loadTransferable(type: TransferredPhoto.self) else {
                    throw AttachmentSelectionError.unavailablePhoto
                }
                return photo.file
            }
        }
        .onChange(of: presented) { _, shown in
            if !shown, item == nil { controller.cancelAttachment(selection) }
        }
    }
}

private struct FileAttachmentPicker: UIViewControllerRepresentable {
    let selection: AttachmentSelection
    let controller: TerminalSessionController

    func makeCoordinator() -> Coordinator { Coordinator(selection: selection, controller: controller) }

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.item], asCopy: false)
        picker.allowsMultipleSelection = false
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ controller: UIDocumentPickerViewController, context: Context) {}

    @MainActor
    final class Coordinator: NSObject, UIDocumentPickerDelegate {
        let selection: AttachmentSelection
        let controller: TerminalSessionController

        init(selection: AttachmentSelection, controller: TerminalSessionController) {
            self.selection = selection
            self.controller = controller
        }

        func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
            self.controller.cancelAttachment(selection)
        }

        func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
            guard let url = urls.first else {
                self.controller.cancelAttachment(selection)
                return
            }
            self.controller.prepareAttachment(selection) {
                try await stageAttachment { try StagedAttachment.copySecurityScoped(url) }
            }
        }
    }
}

private struct CameraAttachmentPicker: View {
    let selection: AttachmentSelection
    let controller: TerminalSessionController
    @State private var authorized = false

    var body: some View {
        Group {
            if authorized {
                CameraCapture(selection: selection, controller: controller).ignoresSafeArea()
            } else {
                ProgressView("Checking camera access…")
            }
        }
        .task {
            guard UIImagePickerController.isSourceTypeAvailable(.camera) else {
                controller.attachmentFailed(AttachmentSelectionError.cameraUnavailable, selection: selection)
                return
            }
            let allowed: Bool
            switch AVCaptureDevice.authorizationStatus(for: .video) {
            case .authorized: allowed = true
            case .notDetermined: allowed = await AVCaptureDevice.requestAccess(for: .video)
            default: allowed = false
            }
            guard !Task.isCancelled else { return }
            if allowed {
                authorized = true
            } else {
                controller.attachmentFailed(AttachmentSelectionError.cameraDenied, selection: selection)
            }
        }
    }
}

private struct CameraCapture: UIViewControllerRepresentable {
    let selection: AttachmentSelection
    let controller: TerminalSessionController

    func makeCoordinator() -> Coordinator { Coordinator(selection: selection, controller: controller) }

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.mediaTypes = [UTType.image.identifier]
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ controller: UIImagePickerController, context: Context) {}

    @MainActor
    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let selection: AttachmentSelection
        let controller: TerminalSessionController

        init(selection: AttachmentSelection, controller: TerminalSessionController) {
            self.selection = selection
            self.controller = controller
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
            controller.cancelAttachment(selection)
        }

        func imagePickerController(_ picker: UIImagePickerController,
                                   didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]) {
            guard let image = info[.originalImage] as? UIImage else {
                controller.attachmentFailed(AttachmentSelectionError.cameraEncoding, selection: selection)
                return
            }
            controller.prepareAttachment(selection) {
                try await stageAttachment {
                    guard let jpeg = image.jpegData(compressionQuality: 0.9) else {
                        throw AttachmentSelectionError.cameraEncoding
                    }
                    return try StagedAttachment.jpeg(jpeg)
                }
            }
        }
    }
}

private func stageAttachment(_ operation: @escaping @Sendable () throws -> StagedAttachment) async throws -> StagedAttachment {
    let task = Task.detached(priority: .userInitiated, operation: operation)
    return try await withTaskCancellationHandler {
        try await task.value
    } onCancel: {
        task.cancel()
    }
}
