import Foundation
import XCTest
@testable import Delux

final class AttachmentProtocolTests: XCTestCase {
    private let identity = UUID(uuidString: "11111111-2222-3333-4444-555555555555")!
    private let directory = "/tmp/delux-attachment-11111111-2222-3333-4444-555555555555.aB09CdEF"

    private func frame(path: String, bytes: String) -> Data {
        Data("DELUX_ATTACHMENT_1\n\(path)\n\(bytes)\nDELUX_END\n".utf8)
    }

    func testReceiptPreservesOriginalNameAndProducesUnsubmittedPath() throws {
        let upload = try AttachmentProtocol.Upload(filename: "Summer's 雪 photo.JPG", byteCount: 17, identity: identity)
        let path = directory + "/attachment.jpg"
        let attachment = try upload.receipt(frame(path: path, bytes: "17"))
        XCTAssertEqual(attachment.remotePath, path)
        XCTAssertEqual(attachment.byteCount, 17)
        XCTAssertEqual(attachment.name, "Summer's 雪 photo.JPG")
        XCTAssertEqual(attachment.pasteText, "'\(path)' ")
        XCTAssertFalse(attachment.pasteText.unicodeScalars.contains { CharacterSet.controlCharacters.contains($0) })
    }

    func testShellMetacharactersInNameDoNotBecomeRemoteFilename() throws {
        for name in ["$(touch injected).txt", "`; echo oops;`.txt", "a' b.txt", "--option.txt", "a\\b.txt"] {
            let upload = try AttachmentProtocol.Upload(filename: name, byteCount: 1, identity: identity)
            let attachment = try upload.receipt(frame(path: directory + "/attachment.txt", bytes: "1"))
            XCTAssertEqual(attachment.name, name)
            XCTAssertEqual(attachment.remotePath, directory + "/attachment.txt")
        }
    }

    func testUnsafeOrLongExtensionsUseGeneratedBasename() throws {
        for name in ["photo.雪", "file.a'b", "file.$(id)", "file.abcdefghijklmnopq", "no extension"] {
            let upload = try AttachmentProtocol.Upload(filename: name, byteCount: 0, identity: identity)
            let attachment = try upload.receipt(frame(path: directory + "/attachment", bytes: "0"))
            XCTAssertEqual(attachment.name, name)
            XCTAssertEqual(attachment.remotePath, directory + "/attachment")
        }
    }

    func testUnicodeFormatCharactersInDisplayNameRemainUsable() throws {
        for name in ["joined\u{200D}name.pdf", "joined\u{200C}name.pdf"] {
            let upload = try AttachmentProtocol.Upload(filename: name, byteCount: 0, identity: identity)
            let attachment = try upload.receipt(frame(path: directory + "/attachment.pdf", bytes: "0"))
            XCTAssertEqual(attachment.name, name)
            XCTAssertEqual(attachment.pasteText, "'\(directory)/attachment.pdf' ")
        }
    }

    func testPathComponentsAreNotUsedAsDisplayName() throws {
        let upload = try AttachmentProtocol.Upload(filename: "../../report.pdf", byteCount: 0, identity: identity)
        let attachment = try upload.receipt(frame(path: directory + "/attachment.pdf", bytes: "0"))
        XCTAssertEqual(attachment.name, "report.pdf")
    }

    func testControlsAndMissingNamesAreRejected() {
        for name in ["", ".", "..", "/", "a\nb.png", "a\rb", "a\tb", "a\u{1b}[31m", "a\0b", "a\u{7f}b", "a\u{85}b"] {
            XCTAssertThrowsError(try AttachmentProtocol.Upload(filename: name, byteCount: 0)) {
                XCTAssertEqual($0 as? AttachmentProtocolError, .invalidFilename)
            }
        }
    }

    func testEmptyAndMaximumSizeCanBeAcknowledged() throws {
        let sizes: [Int64] = [0, 100 * 1024 * 1024]
        for size in sizes {
            let upload = try AttachmentProtocol.Upload(filename: "file", byteCount: size, identity: identity)
            let attachment = try upload.receipt(frame(path: directory + "/attachment", bytes: String(size)))
            XCTAssertEqual(attachment.byteCount, size)
        }
    }

    func testOversizedAndNegativeSizesAreRejected() {
        XCTAssertThrowsError(try AttachmentProtocol.Upload(filename: "file", byteCount: 100 * 1024 * 1024 + 1)) {
            XCTAssertEqual($0 as? AttachmentProtocolError, .tooLarge)
        }
        XCTAssertThrowsError(try AttachmentProtocol.Upload(filename: "file", byteCount: -1)) {
            XCTAssertEqual($0 as? AttachmentProtocolError, .invalidFile)
        }
    }

    func testReceiptRequiresExactCanonicalByteCount() throws {
        let upload = try AttachmentProtocol.Upload(filename: "file", byteCount: 17, identity: identity)
        for size in ["0", "16", "18", "017", "+17", "17 ", " 17", "17\r", "18446744073709551616"] {
            XCTAssertThrowsError(try upload.receipt(frame(path: directory + "/attachment", bytes: size))) {
                XCTAssertEqual($0 as? AttachmentProtocolError, .invalidReceipt)
            }
        }
    }

    func testReceiptCannotPointOutsideThisUpload() throws {
        let upload = try AttachmentProtocol.Upload(filename: "file.txt", byteCount: 2, identity: identity)
        for path in [
            "/etc/attachment.txt",
            "tmp/delux-attachment-11111111-2222-3333-4444-555555555555.aB09CdEF/attachment.txt",
            directory.replacingOccurrences(of: "11111111", with: "99999999") + "/attachment.txt",
            directory + "/../attachment.txt",
            directory + "/other.txt",
            directory + "/attachment.txt/extra",
            directory + "/\u{1b}attachment.txt",
            directory.replacingOccurrences(of: "aB09CdEF", with: "aB09CdE") + "/attachment.txt",
            directory.replacingOccurrences(of: "aB09CdEF", with: "aB09CdEFG") + "/attachment.txt",
            directory.replacingOccurrences(of: "aB09CdEF", with: "aB09C.EF") + "/attachment.txt"
        ] {
            XCTAssertThrowsError(try upload.receipt(frame(path: path, bytes: "2"))) {
                XCTAssertEqual($0 as? AttachmentProtocolError, .invalidReceipt)
            }
        }
    }

    func testReceiptRejectsTruncationExtraRecordsAndInvalidEncoding() throws {
        let upload = try AttachmentProtocol.Upload(filename: "file", byteCount: 2, identity: identity)
        let valid = frame(path: directory + "/attachment", bytes: "2")
        var invalidUTF8 = valid
        invalidUTF8.insert(0xff, at: 0)
        for data in [Data(valid.dropLast()), valid + valid, Data("banner\n".utf8) + valid,
                     valid + Data("extra".utf8), invalidUTF8, Data(repeating: 65, count: 4097), Data()] {
            XCTAssertThrowsError(try upload.receipt(data)) {
                XCTAssertEqual($0 as? AttachmentProtocolError, .invalidReceipt)
            }
        }
    }
}
