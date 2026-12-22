import XCTest

/// Drives what lives outside Hollow's own window on a simulator: system alerts,
/// the photo picker, the Files sheet. Steps come from TAP_STEPS, separated by `|`:
///   alert <button>      tap a SpringBoard alert's button (skips when none shows)
///   tap <label>         tap the first button, cell, image or text with that label
///   cell <n>            tap the n-th picture of the picker
///   begins <label>      tap the first element whose label begins with it
///   wait <seconds>
///   tree                print the element tree
final class Tap: XCTestCase {
  func testSteps() throws {
    let steps = (ProcessInfo.processInfo.environment["TAP_STEPS"] ?? "").split(separator: "|").map(String.init)
    let board = XCUIApplication(bundleIdentifier: "com.apple.springboard")
    let app = XCUIApplication(bundleIdentifier: "com.anonlisten.hollow")
    for s in steps {
      let parts = s.split(separator: " ", maxSplits: 1).map(String.init)
      let arg = parts.count > 1 ? parts[1] : ""
      switch parts[0] {
      case "alert":
        let b = board.buttons[arg]
        if b.waitForExistence(timeout: 5) { b.tap() } else { print("TAP no alert \(arg)") }
      case "tap":
        let e = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", arg)).firstMatch
        XCTAssertTrue(e.waitForExistence(timeout: 15), "nothing says \(arg)")
        e.tap()
      case "begins":
        let e = app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH %@", arg)).firstMatch
        XCTAssertTrue(e.waitForExistence(timeout: 15), "nothing begins with \(arg)")
        e.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
      case "cell":
        let c = app.scrollViews.otherElements.images.element(boundBy: Int(arg) ?? 0)
        XCTAssertTrue(c.waitForExistence(timeout: 15), "no picture \(arg)")
        c.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
      case "wait": sleep(UInt32(arg) ?? 1)
      case "tree": print("TAPTREE\n" + app.debugDescription)
      default: XCTFail("unknown step \(s)")
      }
    }
  }
}
