import Foundation
import XCTest
@testable import Delux

final class AttachmentFlowTests: XCTestCase {
    private func selection(generation: Int = 7) -> AttachmentSelection {
        let computer = Computer(name: "Laptop", hostname: "example.invalid", username: "dev")
        let session = RemoteSession(id: "$1", name: "work", windows: 1,
                                    serverPID: 42, serverStarted: 100, created: 101)
        return AttachmentSelection(source: .files, computer: computer,
                                   route: SessionRoute(computerID: computer.id, session: session),
                                   generation: generation)
    }

    private func accepts(_ state: AttachmentState, _ selection: AttachmentSelection, generation: Int? = nil) -> Bool {
        state.accepts(selection, computer: selection.computer, route: selection.route,
                      generation: generation ?? selection.generation)
    }

    func testCanceledPickerAndQueuedInsertionRejectLateCompletion() {
        let selected = selection()
        XCTAssertTrue(accepts(.selecting(selected), selected))
        XCTAssertTrue(accepts(.inserting(selected, name: "photo.jpg"), selected))
        XCTAssertFalse(accepts(.idle, selected))
        XCTAssertFalse(accepts(.failed("Canceled connection"), selected))
    }

    func testReplacementSelectionRejectsOlderPickerAndUploadCallbacks() {
        let old = selection()
        let replacement = AttachmentSelection(source: .photos, computer: old.computer,
                                              route: old.route, generation: old.generation)
        let state = AttachmentState.uploading(replacement, name: "photo.heic", sent: 2, total: 10)
        XCTAssertTrue(accepts(state, replacement))
        XCTAssertFalse(accepts(state, old))
    }

    func testReconnectCannotAcceptSelectionFromSameRouteAndPreviousGeneration() {
        let selected = selection()
        let state = AttachmentState.inserting(selected, name: "note.txt")
        XCTAssertTrue(accepts(state, selected))
        XCTAssertFalse(accepts(state, selected, generation: selected.generation + 1))
    }

    func testChangedComputerOrTmuxSessionRejectsTransfer() {
        let selected = selection()
        let state = AttachmentState.preparing(selected)
        var changed = selected.computer
        changed.hostname = "other.invalid"
        XCTAssertFalse(state.accepts(selected, computer: changed, route: selected.route,
                                     generation: selected.generation))
        var session = selected.route.session
        session.serverStarted += 1
        let route = SessionRoute(computerID: selected.computer.id, session: session)
        XCTAssertFalse(state.accepts(selected, computer: selected.computer, route: route,
                                     generation: selected.generation))
    }

    @MainActor
    func testDisconnectedControllerDoesNotStartPickerOrAcceptLateFailure() {
        let selected = selection()
        let controller = TerminalSessionController(computer: selected.computer, route: selected.route)
        controller.beginAttachment(.files)
        XCTAssertEqual(controller.attachmentState, .idle)
        controller.close()
        controller.attachmentFailed(AttachmentSelectionError.cameraDenied, selection: selected)
        XCTAssertEqual(controller.attachmentState, .idle)
    }

    @MainActor
    func testUncertainInsertionWarningSurvivesConnectionInvalidationInEitherOrder() throws {
        let selected = selection()
        let attachment = try uploaded()
        for disconnectFirst in [false, true] {
            let controller = TerminalSessionController(computer: selected.computer, route: selected.route)
            if disconnectFirst { controller.suspend() }
            controller.attachmentInsertionFailed(NSError(
                domain: "AttachmentWrite", code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Connection lost during paste"]
            ), attachment: attachment)
            guard case .failed(let message) = controller.attachmentState else {
                return XCTFail("An uncertain paste needs an actionable warning")
            }
            XCTAssertTrue(message.contains("Connection lost during paste"))
            XCTAssertTrue(message.contains(attachment.remotePath))
            let warning = controller.attachmentState
            if !disconnectFirst { controller.suspend() }
            XCTAssertEqual(controller.attachmentState, warning)
            controller.cancelAttachment()
            XCTAssertEqual(controller.attachmentState, .idle)
        }
    }

    private func fixture() throws -> URL {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: url) }
        return url
    }

    func testStagingPreservesFormatAndIsIndependentOfOriginalFile() throws {
        let directory = try fixture()
        let original = directory.appendingPathComponent("family photo.heic")
        try Data([1, 2, 3]).write(to: original)
        let file = try StagedAttachment.copy(from: original)
        defer { file.remove() }
        try Data([9]).write(to: original)
        XCTAssertEqual(file.name, "family photo.heic")
        XCTAssertEqual(file.byteCount, 3)
        XCTAssertEqual(try Data(contentsOf: file.url), Data([1, 2, 3]))
        let attributes = try FileManager.default.attributesOfItem(atPath: file.url.deletingLastPathComponent().path)
        XCTAssertEqual((attributes[.posixPermissions] as? NSNumber)?.intValue, 0o700)
        file.remove()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.url.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: original.path))
    }

    func testUnclaimedLatePickerFileIsRemovedWhenReleased() throws {
        let directory = try fixture()
        let original = directory.appendingPathComponent("photo.png")
        try Data([1]).write(to: original)
        var file: StagedAttachment? = try StagedAttachment.copy(from: original)
        let copiedURL = try XCTUnwrap(file?.url)
        XCTAssertTrue(FileManager.default.fileExists(atPath: copiedURL.path))
        file = nil
        XCTAssertFalse(FileManager.default.fileExists(atPath: copiedURL.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: copiedURL.deletingLastPathComponent().path))
    }

    func testDirectoriesAndOversizeSparseFilesAreRejected() throws {
        let directory = try fixture()
        XCTAssertThrowsError(try StagedAttachment.copy(from: directory)) {
            XCTAssertEqual($0 as? AttachmentSelectionError, .notAFile)
        }
        let original = directory.appendingPathComponent("large.bin")
        XCTAssertTrue(FileManager.default.createFile(atPath: original.path, contents: nil))
        let handle = try FileHandle(forWritingTo: original)
        try handle.truncate(atOffset: UInt64(AttachmentProtocol.maximumBytes + 1))
        try handle.close()
        XCTAssertThrowsError(try StagedAttachment.copy(from: original)) {
            XCTAssertEqual($0 as? AttachmentSelectionError, .tooLarge)
        }
    }

    func testCanceledPreparationDoesNotReturnAnOwnedCopy() async throws {
        let directory = try fixture()
        let original = directory.appendingPathComponent("note.txt")
        try Data([1, 2]).write(to: original)
        let task = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try StagedAttachment.copy(from: original)
        }
        do {
            let file = try await task.value
            file.remove()
            XCTFail("Canceled preparation returned a file")
        } catch {
            XCTAssertTrue(error is CancellationError)
        }
    }

    private func uploaded(_ filename: String = "photo.jpg") throws -> UploadedAttachment {
        let identity = try XCTUnwrap(UUID(uuidString: "00000000-0000-0000-0000-000000000000"))
        let upload = try AttachmentProtocol.Upload(filename: filename, byteCount: 1, identity: identity)
        return try upload.receipt(Data("DELUX_ATTACHMENT_1\n/tmp/delux-attachment-00000000-0000-0000-0000-000000000000.Ab12Cd34/attachment.jpg\n1\nDELUX_END\n".utf8))
    }

    func testPasteCannotExecuteFilenameShellCharactersOrSubmitDraft() throws {
        let uploaded = try uploaded("a' $(echo hello).jpg")
        let data = AttachmentPaste.data(uploaded, bracketed: false)
        let text = try XCTUnwrap(String(data: data, encoding: .utf8))
        XCTAssertEqual(text, "'/tmp/delux-attachment-00000000-0000-0000-0000-000000000000.Ab12Cd34/attachment.jpg' ")
        XCTAssertFalse(data.contains(10))
        XCTAssertFalse(data.contains(13))
        XCTAssertFalse(data.contains(27))
        XCTAssertFalse(data.contains(21))
    }

    func testBracketedPasteAddsOnlyIntentionalFraming() throws {
        let uploaded = try uploaded()
        let data = AttachmentPaste.data(uploaded, bracketed: true)
        XCTAssertEqual(String(data: data, encoding: .utf8), "\u{1b}[200~'/tmp/delux-attachment-00000000-0000-0000-0000-000000000000.Ab12Cd34/attachment.jpg' \u{1b}[201~")
        XCTAssertFalse(data.contains(10))
        XCTAssertFalse(data.contains(13))
    }
}
