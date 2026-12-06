import Foundation
import SwiftTerm
import UniformTypeIdentifiers

struct AttachmentSelection: Equatable, Identifiable {
    enum Source: String, CaseIterable {
        case photos = "Photos", camera = "Camera", files = "Files"
    }

    let id = UUID()
    let source: Source
    let computer: Computer
    let route: SessionRoute
    let generation: Int

    func matches(computer: Computer, route: SessionRoute, generation: Int) -> Bool {
        self.computer == computer && self.route == route && self.generation == generation
    }
}

enum AttachmentState: Equatable {
    case idle
    case selecting(AttachmentSelection)
    case preparing(AttachmentSelection)
    case uploading(AttachmentSelection, name: String, sent: Int64, total: Int64)
    case inserting(AttachmentSelection, name: String)
    case failed(String)

    var selection: AttachmentSelection? {
        switch self {
        case .selecting(let selection), .preparing(let selection),
             .uploading(let selection, _, _, _), .inserting(let selection, _): return selection
        case .idle, .failed: return nil
        }
    }

    func accepts(_ selection: AttachmentSelection, computer: Computer, route: SessionRoute, generation: Int) -> Bool {
        self.selection == selection && selection.matches(computer: computer, route: route, generation: generation)
    }
}

enum AttachmentSelectionError: LocalizedError, Equatable {
    case notAFile
    case tooLarge
    case unavailablePhoto
    case cameraUnavailable
    case cameraDenied
    case cameraEncoding

    var errorDescription: String? {
        switch self {
        case .notAFile: return "Choose a regular file, not a folder."
        case .tooLarge: return "Attachments must be 100 MiB or smaller."
        case .unavailablePhoto: return "The selected photo could not be read. Try downloading it to your phone first."
        case .cameraUnavailable: return "A camera is not available on this device. Choose Photos or Files instead."
        case .cameraDenied: return "Camera access is off. Allow camera access for Delux in Settings, or choose Photos or Files."
        case .cameraEncoding: return "The camera image could not be saved as JPEG."
        }
    }
}

/// The only file passed to the upload transport. Its contents never change after staging.
final class StagedAttachment: @unchecked Sendable {
    let url: URL
    let name: String
    let byteCount: Int64
    private let directory: URL

    private init(url: URL, name: String, byteCount: Int64, directory: URL) {
        self.url = url
        self.name = name
        self.byteCount = byteCount
        self.directory = directory
    }

    deinit { remove() }

    func remove() {
        try? FileManager.default.removeItem(at: directory)
    }

    static func copySecurityScoped(_ source: URL) throws -> StagedAttachment {
        let accessed = source.startAccessingSecurityScopedResource()
        defer { if accessed { source.stopAccessingSecurityScopedResource() } }
        let coordinator = NSFileCoordinator()
        var coordinationError: NSError?
        var result: Result<StagedAttachment, Error>?
        coordinator.coordinate(readingItemAt: source, options: [], error: &coordinationError) { url in
            result = Result { try copy(from: url) }
        }
        if let coordinationError { throw coordinationError }
        guard let result else { throw AttachmentSelectionError.notAFile }
        return try result.get()
    }

    static func copy(from source: URL) throws -> StagedAttachment {
        try Task.checkCancellation()
        let values = try source.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey, .contentTypeKey])
        guard values.isRegularFile == true else { throw AttachmentSelectionError.notAFile }
        if let size = values.fileSize, Int64(size) > AttachmentProtocol.maximumBytes {
            throw AttachmentSelectionError.tooLarge
        }
        var name = source.lastPathComponent
        if source.pathExtension.isEmpty, let ext = values.contentType?.preferredFilenameExtension {
            name += "." + ext
        }
        return try create(name: name) { destination in
            let input = try FileHandle(forReadingFrom: source)
            defer { try? input.close() }
            var total: Int64 = 0
            while true {
                try Task.checkCancellation()
                guard let chunk = try input.read(upToCount: 64 * 1024), !chunk.isEmpty else { break }
                total += Int64(chunk.count)
                guard total <= AttachmentProtocol.maximumBytes else { throw AttachmentSelectionError.tooLarge }
                try destination.write(contentsOf: chunk)
            }
            return total
        }
    }

    static func jpeg(_ data: Data) throws -> StagedAttachment {
        guard Int64(data.count) <= AttachmentProtocol.maximumBytes else { throw AttachmentSelectionError.tooLarge }
        return try create(name: "Camera.jpg") { destination in
            try Task.checkCancellation()
            try destination.write(contentsOf: data)
            return Int64(data.count)
        }
    }

    private static func create(name: String, write: (FileHandle) throws -> Int64) throws -> StagedAttachment {
        let manager = FileManager.default
        let directory = manager.temporaryDirectory.appendingPathComponent("delux-attachment-" + UUID().uuidString, isDirectory: true)
        try manager.createDirectory(at: directory, withIntermediateDirectories: false,
                                    attributes: [.posixPermissions: 0o700])
        let url = directory.appendingPathComponent("payload")
        do {
            guard manager.createFile(atPath: url.path, contents: nil, attributes: [.posixPermissions: 0o600]) else {
                throw CocoaError(.fileWriteUnknown)
            }
            let output = try FileHandle(forWritingTo: url)
            let count: Int64
            do {
                count = try write(output)
                try output.close()
            } catch {
                try? output.close()
                throw error
            }
            try Task.checkCancellation()
            try manager.setAttributes([.posixPermissions: 0o400], ofItemAtPath: url.path)
            return StagedAttachment(url: url, name: name, byteCount: count, directory: directory)
        } catch {
            try? manager.removeItem(at: directory)
            throw error
        }
    }
}

enum AttachmentPaste {
    static func data(_ attachment: UploadedAttachment, bracketed: Bool) -> Data {
        let text = attachment.pasteText
        var bytes = Data()
        if bracketed { bytes.append(contentsOf: EscapeSequences.bracketedPasteStart) }
        bytes.append(contentsOf: text.utf8)
        if bracketed { bytes.append(contentsOf: EscapeSequences.bracketedPasteEnd) }
        return bytes
    }
}
