import Foundation
import XCTest
@testable import Delux

final class SSHAttachmentTests: XCTestCase {
    private func temporaryDirectory() throws -> URL {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        addTeardownBlock { try FileManager.default.removeItem(at: directory) }
        return directory
    }

    func testReaderPreservesBinaryBytesAndBoundsEveryChunk() async throws {
        let directory = try temporaryDirectory()
        let file = directory.appendingPathComponent("binary")
        let bytes = Data((0..<(64 * 1024 * 2 + 19)).map { UInt8(truncatingIfNeeded: $0) })
        try bytes.write(to: file)
        let reader = AttachmentFileReader()
        let size = try await reader.open(file)
        XCTAssertEqual(size, Int64(bytes.count))
        var received = Data()
        while let chunk = try await reader.readChunk() {
            XCTAssertLessThanOrEqual(chunk.count, 64 * 1024)
            received.append(chunk)
        }
        await reader.close()
        XCTAssertEqual(received, bytes)
    }

    func testReaderAcceptsEmptyFile() async throws {
        let file = try temporaryDirectory().appendingPathComponent("empty")
        try Data().write(to: file)
        let reader = AttachmentFileReader()
        let size = try await reader.open(file)
        let chunk = try await reader.readChunk()
        await reader.close()
        XCTAssertEqual(size, 0)
        XCTAssertNil(chunk)
    }

    func testReaderRejectsDirectoryAndSymbolicLink() async throws {
        let directory = try temporaryDirectory()
        let file = directory.appendingPathComponent("file")
        let link = directory.appendingPathComponent("link")
        try Data([1]).write(to: file)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: file)
        for url in [directory, link] {
            let reader = AttachmentFileReader()
            do {
                _ = try await reader.open(url)
                XCTFail("Non-regular attachment was accepted")
            } catch {
                XCTAssertEqual(error as? AttachmentProtocolError, .invalidFile)
            }
            await reader.close()
        }
    }

    func testReaderEnforcesLimitBeforeReadingSparseFile() async throws {
        let file = try temporaryDirectory().appendingPathComponent("large")
        try Data().write(to: file)
        let writer = try FileHandle(forWritingTo: file)
        defer { try? writer.close() }
        try writer.truncate(atOffset: 100 * 1024 * 1024)
        let reader = AttachmentFileReader()
        let size = try await reader.open(file)
        XCTAssertEqual(size, 100 * 1024 * 1024)
        await reader.close()
        try writer.truncate(atOffset: 100 * 1024 * 1024 + 1)
        do {
            _ = try await reader.open(file)
            XCTFail("Oversized attachment was accepted")
        } catch {
            XCTAssertEqual(error as? AttachmentProtocolError, .tooLarge)
        }
        await reader.close()
    }

    func testReaderRejectsFileTruncatedAfterOpening() async throws {
        let file = try temporaryDirectory().appendingPathComponent("truncated")
        try Data([1, 2, 3]).write(to: file)
        let reader = AttachmentFileReader()
        _ = try await reader.open(file)
        let writer = try FileHandle(forWritingTo: file)
        try writer.truncate(atOffset: 1)
        try writer.close()
        do {
            while let _ = try await reader.readChunk() {}
            XCTFail("Truncated attachment was accepted")
        } catch {
            XCTAssertEqual(error as? AttachmentProtocolError, .changedFile)
        }
        await reader.close()
    }

    func testReaderRejectsFileExpandedAfterOpening() async throws {
        let file = try temporaryDirectory().appendingPathComponent("expanded")
        try Data([1]).write(to: file)
        let reader = AttachmentFileReader()
        _ = try await reader.open(file)
        let writer = try FileHandle(forWritingTo: file)
        try writer.seekToEnd()
        try writer.write(contentsOf: Data([2]))
        try writer.close()
        do {
            while let _ = try await reader.readChunk() {}
            XCTFail("Expanded attachment was accepted")
        } catch {
            XCTAssertEqual(error as? AttachmentProtocolError, .changedFile)
        }
        await reader.close()
    }

    func testReaderRechecksSizeAtEndOfStream() async throws {
        let file = try temporaryDirectory().appendingPathComponent("changed-after-read")
        try Data([1, 2, 3]).write(to: file)
        let reader = AttachmentFileReader()
        _ = try await reader.open(file)
        let chunk = try await reader.readChunk()
        XCTAssertEqual(chunk, Data([1, 2, 3]))
        let writer = try FileHandle(forWritingTo: file)
        try writer.truncate(atOffset: 0)
        try writer.close()
        do {
            _ = try await reader.readChunk()
            XCTFail("Changed attachment was accepted at EOF")
        } catch {
            XCTAssertEqual(error as? AttachmentProtocolError, .changedFile)
        }
        await reader.close()
    }

    func testCancelledReaderDoesNotReturnMoreBytes() async throws {
        let file = try temporaryDirectory().appendingPathComponent("cancelled")
        try Data([1, 2, 3]).write(to: file)
        let reader = AttachmentFileReader()
        _ = try await reader.open(file)
        let task = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await reader.readChunk()
        }
        do {
            _ = try await task.value
            XCTFail("Cancelled read returned data")
        } catch {
            XCTAssertTrue(error is CancellationError)
        }
        await reader.close()
    }
}
