import AppKit
import Foundation
import Testing
@testable import WallyCore

struct RemoteImageProbeTests {
    @Test func theWeightIsTheTotalOfTheRange() {
        #expect(RemoteImageProbe.total(ofContentRange: "bytes 0-131071/444342") == 444_342)
        #expect(RemoteImageProbe.total(ofContentRange: "bytes 0-99/*") == nil)
        #expect(RemoteImageProbe.total(ofContentRange: "nonsense") == nil)
    }

    @Test func thePixelSizeIsReadFromTheFirstBytes() throws {
        let image = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 64, pixelsHigh: 36, bitsPerSample: 8,
                                     samplesPerPixel: 3, hasAlpha: false, isPlanar: false,
                                     colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
        let png = try #require(image?.representation(using: .png, properties: [:]))
        let size = try #require(RemoteImageProbe.pixelSize(of: png.dropLast(12)))
        #expect(size.width == 64 && size.height == 36)
        #expect(RemoteImageProbe.pixelSize(of: Data("not an image".utf8)) == nil)
    }

    @Test func detailsReadAsASizeAndAWeight() {
        let details = RemoteImageDetails(width: 3840, height: 2160, bytes: nil)
        #expect(details.sizeLabel == "3840×2160")
        #expect(details.weightLabel == nil)
    }
}
