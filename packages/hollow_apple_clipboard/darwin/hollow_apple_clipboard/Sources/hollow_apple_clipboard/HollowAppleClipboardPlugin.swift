import Foundation
import ImageIO

#if os(iOS)
  import Flutter
  import UIKit
#elseif os(macOS)
  import FlutterMacOS
  import AppKit
#endif

/// The image and file clipboard behind Hollow's paste and "Copy image" on
/// Apple: it only reads and writes the system pasteboard and never touches a
/// file of its own. Dart decides what a paste is and which type each item is
/// read as (lib/src/ui/chat/clipboard_paste.dart, `appleImageReads`).
public final class HollowAppleClipboardPlugin: NSObject, FlutterPlugin {
  /// The types read as they are and written, and the only types a read
  /// answers in.
  static let imageTypes = [
    "public.png", "public.jpeg", "com.compuserve.gif",
    "org.webmproject.webp", "com.microsoft.bmp", "public.tiff",
  ]
  static let fileURLType = "public.file-url"
  #if os(iOS)
    /// Photos converted to JPEG here, and an image UIKit holds as an object.
    static let heicTypes = ["public.heic", "public.heif"]
    static let uiImageType = "com.apple.uikit.image"
    static let readTypes = imageTypes + heicTypes + [uiImageType]
  #else
    static let readTypes = imageTypes
  #endif

  public static func register(with registrar: FlutterPluginRegistrar) {
    #if os(iOS)
      let messenger = registrar.messenger()
    #else
      let messenger = registrar.messenger
    #endif
    let channel = FlutterMethodChannel(
      name: "hollow/apple_clipboard", binaryMessenger: messenger)
    registrar.addMethodCallDelegate(HollowAppleClipboardPlugin(), channel: channel)
  }

  public func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    let args = call.arguments as? [String: Any] ?? [:]
    switch call.method {
    case "offer":
      let files = listedFiles()
      result(["items": itemTypes(), "files": files.readable, "unopened": files.unopened])
    case "probe":
      // What a menu may offer before the person pastes: types only, never
      // content, so iOS shows no paste prompt for merely opening a menu.
      result(["types": probedTypes(), "files": hasFileURLs()])
    case "read":
      // A pasteboard item can be any size: past maxBytes (or maxPixels for an
      // encode) only that verdict crosses to Dart, never the bytes.
      guard let type = args["type"] as? String,
        Self.readTypes.contains(type),
        let item = (args["item"] as? NSNumber)?.intValue, item >= 0,
        let maxBytes = (args["maxBytes"] as? NSNumber)?.intValue, maxBytes > 0
      else {
        result(FlutterError(code: "bad_args", message: nil, details: nil))
        return
      }
      let maxPixels = (args["maxPixels"] as? NSNumber)?.intValue ?? Self.maxPixels
      guard maxPixels > 0 else {
        result(FlutterError(code: "bad_args", message: nil, details: nil))
        return
      }
      read(item: item, type: type, maxBytes: maxBytes, maxPixels: maxPixels) { reply in
        DispatchQueue.main.async { result(reply) }
      }
    case "write":
      guard let type = args["type"] as? String, Self.imageTypes.contains(type),
        let bytes = args["bytes"] as? FlutterStandardTypedData
      else {
        result(FlutterError(code: "bad_args", message: nil, details: nil))
        return
      }
      result(write(bytes.data, type: type))
    default:
      #if os(iOS) && DEBUG
        if let done = debugHandle(call.method, args) {
          result(done)
          return
        }
      #endif
      result(FlutterMethodNotImplemented)
    }
  }

  /// The decode bound when Dart names none (Dart's kMaxPastePixels).
  static let maxPixels = 64_000_000

  static func tooLarge(size: Int = 0) -> [String: Any] {
    ["tooLarge": true, "size": size]
  }

  /// A file's bytes, its size checked before anything is read.
  static func bytes(ofFile url: URL, type: String, maxBytes: Int) -> Any? {
    guard let size = (try? url.resourceValues(forKeys: [.fileSizeKey]))?.fileSize
    else { return nil }
    if size > maxBytes { return tooLarge(size: size) }
    guard let data = try? Data(contentsOf: url), !data.isEmpty else { return nil }
    if data.count > maxBytes { return tooLarge(size: data.count) }
    return ["bytes": FlutterStandardTypedData(bytes: data), "type": type]
  }

  /// [image] as PNG when it has alpha, else JPEG at 0.9; no metadata.
  static func encoded(_ image: CGImage, alpha: Bool, maxBytes: Int) -> Any? {
    let type = alpha ? "public.png" : "public.jpeg"
    let out = NSMutableData()
    guard let dest = CGImageDestinationCreateWithData(out, type as CFString, 1, nil)
    else { return nil }
    let props: [CFString: Any] =
      alpha ? [:] : [kCGImageDestinationLossyCompressionQuality: 0.9]
    CGImageDestinationAddImage(dest, image, props as CFDictionary)
    guard CGImageDestinationFinalize(dest), out.length > 0 else { return nil }
    if out.length > maxBytes { return tooLarge(size: out.length) }
    return ["bytes": FlutterStandardTypedData(bytes: out as Data), "type": type]
  }

  #if os(iOS)
    // contains(pasteboardTypes:) and hasImages never raise iOS's paste
    // prompt; the content reads below do, and only after the person pasted.
    private func probedTypes() -> [String] {
      let board = UIPasteboard.general
      var present = Self.readTypes.filter {
        board.contains(pasteboardTypes: [$0], inItemSet: nil)
      }
      if board.hasImages && !present.contains(Self.uiImageType) {
        present.append(Self.uiImageType)
      }
      return present
    }

    private func itemTypes() -> [[String]] {
      (UIPasteboard.general.types(forItemSet: nil) ?? []).map { types in
        Self.readTypes.filter { types.contains($0) }
      }
    }

    private func hasFileURLs() -> Bool {
      UIPasteboard.general.contains(pasteboardTypes: [Self.fileURLType], inItemSet: nil)
    }

    /// The listed files this app can open, and how many it cannot (the Files
    /// app lists File Provider paths outside our sandbox).
    private func listedFiles() -> (readable: [String], unopened: Int) {
      guard hasFileURLs() else { return ([], 0) }
      let datas =
        UIPasteboard.general.data(forPasteboardType: Self.fileURLType, inItemSet: nil) ?? []
      let paths = datas.compactMap { data -> String? in
        guard let text = String(data: data, encoding: .utf8),
          let url = URL(string: text), url.isFileURL
        else { return nil }
        return url.path
      }
      let readable = paths.filter { FileManager.default.isReadableFile(atPath: $0) }
      return (readable, datas.count - readable.count)
    }

    /// Reads off the main thread: the item providers hand a file or an object
    /// on their own queue, and the encode runs there.
    private func read(
      item: Int, type: String, maxBytes: Int, maxPixels: Int,
      done: @escaping (Any?) -> Void
    ) {
      let providers = UIPasteboard.general.itemProviders
      guard item < providers.count else { return done(nil) }
      let provider = providers[item]
      if type == Self.uiImageType {
        guard provider.canLoadObject(ofClass: UIImage.self) else { return done(nil) }
        _ = provider.loadObject(ofClass: UIImage.self) { object, _ in
          guard let image = object as? UIImage else { return done(nil) }
          done(Self.encoded(image, maxBytes: maxBytes, maxPixels: maxPixels))
        }
        return
      }
      guard provider.registeredTypeIdentifiers.contains(type) else { return done(nil) }
      _ = provider.loadFileRepresentation(forTypeIdentifier: type) { url, _ in
        // The file is gone once this returns.
        guard let url else { return done(nil) }
        if Self.heicTypes.contains(type) {
          done(Self.jpeg(fromFile: url, maxBytes: maxBytes, maxPixels: maxPixels))
        } else {
          done(Self.bytes(ofFile: url, type: type, maxBytes: maxBytes))
        }
      }
    }

    /// A UIImage drawn upright and encoded; its pixel count is checked before
    /// it is drawn or encoded.
    static func encoded(_ image: UIImage, maxBytes: Int, maxPixels: Int) -> Any? {
      let width = Int(image.size.width * image.scale)
      let height = Int(image.size.height * image.scale)
      guard width > 0, height > 0 else { return nil }
      if width > maxPixels / height { return tooLarge() }
      if let cg = image.cgImage, image.imageOrientation == .up {
        return encoded(cg, alpha: hasAlpha(cg), maxBytes: maxBytes)
      }
      let alpha = image.cgImage.map(hasAlpha) ?? true
      let format = UIGraphicsImageRendererFormat()
      format.scale = 1
      format.opaque = !alpha
      let size = CGSize(width: width, height: height)
      let upright = UIGraphicsImageRenderer(size: size, format: format).image { _ in
        image.draw(in: CGRect(origin: .zero, size: size))
      }
      guard let cg = upright.cgImage else { return nil }
      return encoded(cg, alpha: alpha && hasAlpha(cg), maxBytes: maxBytes)
    }

    /// Whether any pixel is less than opaque, judged on a copy at most 512
    /// pixels a side: a decoded photo often carries an alpha channel it never
    /// uses, and a photo must not become a PNG for it.
    static func hasAlpha(_ image: CGImage) -> Bool {
      switch image.alphaInfo {
      case .none, .noneSkipFirst, .noneSkipLast: return false
      default: break
      }
      let scale = min(1, 512 / Double(max(image.width, image.height)))
      let w = max(1, Int(Double(image.width) * scale))
      let h = max(1, Int(Double(image.height) * scale))
      guard
        let ctx = CGContext(
          data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
          space: CGColorSpaceCreateDeviceRGB(),
          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
      else { return true }
      ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
      guard let data = ctx.data else { return true }
      let rgba = data.bindMemory(to: UInt8.self, capacity: ctx.bytesPerRow * h)
      let row = ctx.bytesPerRow
      for y in 0..<h {
        for x in 0..<w where rgba[y * row + x * 4 + 3] < 255 { return true }
      }
      return false
    }

    /// A HEIC photo as an upright JPEG (PNG if it has alpha), without its
    /// metadata; the pixel count is read from the header before decoding.
    static func jpeg(fromFile url: URL, maxBytes: Int, maxPixels: Int) -> Any? {
      guard
        let source = CGImageSourceCreateWithURL(
          url as CFURL, [kCGImageSourceShouldCache: false] as CFDictionary),
        let props = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
        let width = props[kCGImagePropertyPixelWidth] as? Int,
        let height = props[kCGImagePropertyPixelHeight] as? Int,
        width > 0, height > 0
      else { return nil }
      if width > maxPixels / height { return tooLarge() }
      let options: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: max(width, height),
      ]
      guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
      else { return nil }
      let alpha = (props[kCGImagePropertyHasAlpha] as? Bool ?? false) && hasAlpha(image)
      return encoded(image, alpha: alpha, maxBytes: maxBytes)
    }

    private func write(_ data: Data, type: String) -> Bool {
      UIPasteboard.general.setData(data, forPasteboardType: type)
      return true
    }

    #if DEBUG
      /// Pasteboard set-ups for integration_test/apple_clipboard_test.dart,
      /// as other apps put them there; debug builds only.
      private func debugHandle(_ method: String, _ args: [String: Any]) -> Any? {
        switch method {
        case "debugSetImages":
          // UIPasteboard.images, the way most apps copy a photo.
          let images = (args["images"] as? [[String: Any]] ?? []).compactMap {
            spec -> UIImage? in
            guard let bytes = spec["bytes"] as? FlutterStandardTypedData,
              let cg = UIImage(data: bytes.data)?.cgImage,
              let orientation = UIImage.Orientation(
                rawValue: (spec["orientation"] as? NSNumber)?.intValue ?? 0)
            else { return nil }
            return UIImage(cgImage: cg, scale: 1, orientation: orientation)
          }
          UIPasteboard.general.images = images
          return images.count
        case "debugSetHeic":
          // One HEIC item with an EXIF orientation, as Files and Photos hold one.
          guard let bytes = args["bytes"] as? FlutterStandardTypedData,
            let cg = UIImage(data: bytes.data)?.cgImage
          else { return false }
          let out = NSMutableData()
          guard
            let dest = CGImageDestinationCreateWithData(out, "public.heic" as CFString, 1, nil)
          else { return false }
          let orientation = (args["orientation"] as? NSNumber)?.intValue ?? 1
          CGImageDestinationAddImage(
            dest, cg, [kCGImagePropertyOrientation: orientation] as CFDictionary)
          guard CGImageDestinationFinalize(dest) else { return false }
          UIPasteboard.general.setItems([["public.heic": out as Data]])
          return true
        case "debugSetItems":
          // Raw items: [{type: bytes}] per item.
          let items: [[String: Any]] = (args["items"] as? [[String: Any]] ?? []).map { item in
            item.compactMapValues { ($0 as? FlutterStandardTypedData)?.data }
          }
          UIPasteboard.general.setItems(items)
          return items.count
        default:
          return nil
        }
      }
    #endif
  #elseif os(macOS)
    private func items() -> [NSPasteboardItem] {
      NSPasteboard.general.pasteboardItems ?? []
    }

    private func probedTypes() -> [String] {
      let present = Set(items().flatMap { $0.types.map(\.rawValue) })
      return Self.readTypes.filter { present.contains($0) }
    }

    private func itemTypes() -> [[String]] {
      items().map { item in
        let types = item.types.map(\.rawValue)
        return Self.readTypes.filter { types.contains($0) }
      }
    }

    private func hasFileURLs() -> Bool {
      items().contains { $0.types.contains(.fileURL) }
    }

    private func listedFiles() -> (readable: [String], unopened: Int) {
      let paths = items().compactMap { item -> String? in
        guard let text = item.string(forType: .fileURL),
          let url = URL(string: text), url.isFileURL
        else { return nil }
        return url.path
      }
      // A missing path is Dart's to judge (a file deleted after the copy).
      let unopened = paths.filter {
        FileManager.default.fileExists(atPath: $0)
          && !FileManager.default.isReadableFile(atPath: $0)
      }
      return (paths.filter { !unopened.contains($0) }, unopened.count)
    }

    /// NSPasteboard gives an item's data only whole, so its size is known
    /// once it is read; past maxBytes only the size crosses to Dart.
    private func read(
      item: Int, type: String, maxBytes: Int, maxPixels: Int,
      done: @escaping (Any?) -> Void
    ) {
      let all = items()
      guard item < all.count else { return done(nil) }
      let pasteType = NSPasteboard.PasteboardType(type)
      guard all[item].types.contains(pasteType),
        let data = all[item].data(forType: pasteType), !data.isEmpty
      else { return done(nil) }
      if data.count > maxBytes { return done(Self.tooLarge(size: data.count)) }
      done(["bytes": FlutterStandardTypedData(bytes: data), "type": type])
    }

    private func write(_ data: Data, type: String) -> Bool {
      let board = NSPasteboard.general
      board.clearContents()
      return board.setData(data, forType: NSPasteboard.PasteboardType(type))
    }
  #endif
}
