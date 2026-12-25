import Foundation
import ImageIO

public struct RemoteImageDetails: Equatable, Sendable {
    public var width: Int
    public var height: Int
    public var bytes: Int64?

    public init(width: Int, height: Int, bytes: Int64?) {
        self.width = width
        self.height = height
        self.bytes = bytes
    }

    public var sizeLabel: String { "\(width)×\(height)" }

    public var weightLabel: String? {
        bytes.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) }
    }
}

public enum RemoteImageProbe {
    public static let userAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"

    static let headerBytes = 128 * 1024

    public static func details(of url: URL, session: URLSession = .shared) async throws -> RemoteImageDetails {
        var request = URLRequest(url: url, timeoutInterval: 20)
        request.setValue("bytes=0-\(headerBytes - 1)", forHTTPHeaderField: "Range")
        request.setValue(userAgent, forHTTPHeaderField: "User-Agent")
        let (data, response) = try await session.data(for: request)
        let http = response as? HTTPURLResponse
        let bytes = http.flatMap { response in
            response.value(forHTTPHeaderField: "Content-Range").flatMap(total(ofContentRange:))
                ?? (response.statusCode == 200 && response.expectedContentLength > 0 ? response.expectedContentLength : nil)
        }
        guard let size = pixelSize(of: data) else { throw URLError(.cannotDecodeContentData) }
        return RemoteImageDetails(width: size.width, height: size.height, bytes: bytes)
    }

    static func total(ofContentRange range: String) -> Int64? {
        guard let slash = range.lastIndex(of: "/") else { return nil }
        return Int64(range[range.index(after: slash)...].trimmingCharacters(in: .whitespaces))
    }

    static func pixelSize(of data: Data) -> (width: Int, height: Int)? {
        let options = [kCGImageSourceShouldCache: false] as CFDictionary
        let source = CGImageSourceCreateIncremental(options)
        CGImageSourceUpdateData(source, data as CFData, false)
        guard let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, options) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int,
              let height = properties[kCGImagePropertyPixelHeight] as? Int
        else { return nil }
        return (width, height)
    }
}
