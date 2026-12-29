import AVFoundation
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// What a media file says about itself: sizes as drawn, after EXIF or track rotation.
struct PrototypeMediaFacts: Equatable, Sendable {
    var width: Int?
    var height: Int?
    var durationMs: Int?
    /// A JPEG of at most `PrototypeMediaProbe.thumbnailPixels` on its long side.
    var thumbnail: Data?
}

/// Reads and draws media files. It opens files only: no camera, microphone or photo library.
enum PrototypeMediaProbe {
    static let thumbnailPixels = 512

    /// `nil` for an image nothing here can decode. A video this system can't open (WebM) is still an
    /// item, without a size, a duration or a first frame.
    static func read(_ file: URL, mimeType: String) async -> PrototypeMediaFacts? {
        if mimeType.hasPrefix("image/") { return image(file) }
        return await timed(file, mimeType: mimeType)
    }

    /// The picture in `file`, upright, at most `pixels` on its long side.
    static func picture(_ file: URL, pixels: Int) -> CGImage? {
        guard let source = CGImageSourceCreateWithURL(file as CFURL, nil) else { return nil }
        return picture(source, pixels: pixels)
    }

    private static func picture(_ source: CGImageSource, pixels: Int) -> CGImage? {
        CGImageSourceCreateThumbnailAtIndex(source, 0, [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            // EXIF orientation is applied here.
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: pixels,
        ] as CFDictionary)
    }

    private static func image(_ file: URL) -> PrototypeMediaFacts? {
        guard let source = CGImageSourceCreateWithURL(file as CFURL, nil),
              let about = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = about[kCGImagePropertyPixelWidth] as? Int,
              let height = about[kCGImagePropertyPixelHeight] as? Int,
              let small = picture(source, pixels: thumbnailPixels)
        else { return nil }
        // Orientations 5 to 8 lie on their side.
        let turned = (about[kCGImagePropertyOrientation] as? Int ?? 1) >= 5
        return PrototypeMediaFacts(
            width: turned ? height : width, height: turned ? width : height, thumbnail: jpeg(small)
        )
    }

    private static func timed(_ file: URL, mimeType: String) async -> PrototypeMediaFacts {
        var facts = PrototypeMediaFacts()
        // The file's name has no extension to tell its type by.
        let asset = AVURLAsset(url: file, options: [AVURLAssetOverrideMIMETypeKey: mimeType])
        if let duration = try? await asset.load(.duration), duration.isNumeric {
            facts.durationMs = Int((duration.seconds * 1000).rounded())
        }
        guard let track = try? await asset.loadTracks(withMediaType: .video).first,
              let (size, transform) = try? await track.load(.naturalSize, .preferredTransform)
        else { return facts }
        let drawn = CGRect(origin: .zero, size: size).applying(transform)
        facts.width = Int(drawn.width.rounded())
        facts.height = Int(drawn.height.rounded())
        let generator = AVAssetImageGenerator(asset: asset)
        generator.appliesPreferredTrackTransform = true
        generator.maximumSize = CGSize(width: thumbnailPixels, height: thumbnailPixels)
        if let frame = try? await generator.image(at: .zero).image { facts.thumbnail = jpeg(frame) }
        return facts
    }

    /// JPEG has no alpha, so what shows through is white.
    private static func jpeg(_ image: CGImage) -> Data? {
        let frame = CGRect(x: 0, y: 0, width: image.width, height: image.height)
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(
                  data: nil, width: image.width, height: image.height, bitsPerComponent: 8, bytesPerRow: 0,
                  space: space, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
              )
        else { return nil }
        context.setFillColor(CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 1))
        context.fill(frame)
        context.draw(image, in: frame)
        let data = NSMutableData()
        guard let flat = context.makeImage(),
              let destination = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(
            destination, flat, [kCGImageDestinationLossyCompressionQuality: 0.85] as CFDictionary
        )
        return CGImageDestinationFinalize(destination) ? data as Data : nil
    }
}
