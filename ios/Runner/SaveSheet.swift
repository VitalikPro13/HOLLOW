import Flutter
import ObjectiveC
import Photos
import UIKit

/// The system's Save sheet for a file Dart already decrypted to a stage
/// (attachment_export.dart), or the photo library for a picture or video. The file picker
/// plugin takes the bytes themselves, which holds a whole video in memory; this one copies
/// from file to file.
///
/// Dart refuses a second Save until the first is answered, so every sheet answers:
/// refused by UIKit, swiped away, closed by the app lock, or gone for any other reason.
final class SaveSheet {
  static let channelName = "hollow/save_sheet"

  private weak var open: Ask?

  func handle(_ call: FlutterMethodCall, over root: UIViewController, _ result: @escaping FlutterResult) {
    if call.method == "close" {
      open?.close()
      return result(nil)
    }
    if call.method == "photosAccess" { return Self.photosAccess(result) }
    if call.method == "photos" {
      let args = call.arguments as? [String: Any]
      guard let path = args?["path"] as? String, let video = args?["video"] as? Bool else {
        return result(FlutterError(code: "bad_args", message: nil, details: nil))
      }
      return Self.intoPhotos(path, video: video, result)
    }
    guard call.method == "save" else { return result(FlutterMethodNotImplemented) }
    guard let path = (call.arguments as? [String: Any])?["path"] as? String else {
      return result(FlutterError(code: "bad_args", message: nil, details: nil))
    }
    guard open?.isAnswered ?? true else {
      return result(FlutterError(code: "busy", message: "A save sheet is already open", details: nil))
    }
    let sheet = UIDocumentPickerViewController(
      forExporting: [URL(fileURLWithPath: path)], asCopy: true)
    var top = root
    while let next = top.presentedViewController, !next.isBeingDismissed { top = next }
    let ask = Ask(sheet, over: top, result)
    open = ask
    top.present(sheet, animated: true)
  }

  /// One sheet's answer. The sheet owns it, so one that UIKit refused or took away answers as
  /// it goes. Asking UIKit right after `present` is no use: this picker shows a moment later,
  /// and until then looks refused.
  private final class Ask: NSObject, UIDocumentPickerDelegate, UIAdaptivePresentationControllerDelegate {
    private static var key: UInt8 = 0
    private weak var presenter: UIViewController?
    private var result: FlutterResult?

    var isAnswered: Bool { result == nil }

    init(_ sheet: UIDocumentPickerViewController, over presenter: UIViewController,
         _ result: @escaping FlutterResult) {
      self.presenter = presenter
      self.result = result
      super.init()
      sheet.delegate = self
      sheet.presentationController?.delegate = self
      objc_setAssociatedObject(sheet, &Ask.key, self, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
    }

    deinit {
      finish(FlutterError(code: "no_sheet", message: "The sheet went away unanswered", details: nil))
    }

    func finish(_ answer: Any?) {
      let waiting = result
      result = nil
      waiting?(answer)
    }

    func close() {
      if !isAnswered { presenter?.dismiss(animated: false) }
      finish(nil)
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
      finish(urls.first?.path)
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
      finish(nil)
    }

    /// A swipe down closes the sheet without a word to the picker's own delegate.
    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
      finish(nil)
    }
  }
}

extension SaveSheet {
  /// "granted", "denied", or "restricted" when the device forbids it (Screen Time, a
  /// management profile) and no setting of the person's can change that. Add-only access:
  /// Hollow never reads the library. The first ask is the system's prompt, which Dart treats
  /// like a sheet.
  static func photosAccess(_ result: @escaping FlutterResult) {
    let answer: (PHAuthorizationStatus) -> Void = { status in
      DispatchQueue.main.async { result(Self.word(for: status)) }
    }
    let status = PHPhotoLibrary.authorizationStatus(for: .addOnly)
    if status == .notDetermined {
      PHPhotoLibrary.requestAuthorization(for: .addOnly, handler: answer)
    } else {
      answer(status)
    }
  }

  private static func word(for status: PHAuthorizationStatus) -> String {
    switch status {
    case .authorized, .limited: return "granted"
    case .restricted: return "restricted"
    default: return "denied"
    }
  }

  /// Adds the staged file to the library by URL, so Photos copies it and no video sits in
  /// memory. "saved", "denied", "restricted", or "refused" when Photos cannot take this file
  /// (a container or codec it does not play) and the Files sheet should. The video check
  /// opens the file, so it runs off the main thread.
  static func intoPhotos(_ path: String, video: Bool, _ result: @escaping FlutterResult) {
    let answer: (String) -> Void = { word in DispatchQueue.main.async { result(word) } }
    DispatchQueue.global(qos: .userInitiated).async {
      if video && !UIVideoAtPathIsCompatibleWithSavedPhotosAlbum(path) { return answer("refused") }
      let status = PHPhotoLibrary.authorizationStatus(for: .addOnly)
      guard status == .authorized else { return answer(Self.word(for: status)) }
      let url = URL(fileURLWithPath: path)
      PHPhotoLibrary.shared().performChanges({
        let options = PHAssetResourceCreationOptions()
        options.originalFilename = url.lastPathComponent
        PHAssetCreationRequest.forAsset()
          .addResource(with: video ? .video : .photo, fileURL: url, options: options)
      }) { done, error in
        if done { return answer("saved") }
        switch (error as? PHPhotosError)?.code {
        case .accessUserDenied: answer("denied")
        case .accessRestricted: answer("restricted")
        default: answer("refused")
        }
      }
    }
  }
}
