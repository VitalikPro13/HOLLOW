import Flutter
import ObjectiveC
import UIKit

/// The system's Save sheet for a file Dart already decrypted to a stage
/// (attachment_export.dart). The file picker plugin takes the bytes themselves, which
/// holds a whole video in memory; this one copies from file to file.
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
