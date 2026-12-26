// swift render.swift pages.json outDir
// Draws each page with the system WebKit and writes an opaque PNG of exactly w x h pixels.
import AppKit
import WebKit

struct Page: Decodable { let out: String; let page: String; let w: Int; let h: Int; let imagePath: String? }

let args = CommandLine.arguments
let here = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let repo = here.deletingLastPathComponent().deletingLastPathComponent()
let raw = try! Data(contentsOf: URL(fileURLWithPath: args[1]))
let pages = try! JSONDecoder().decode([Page].self, from: raw)
let configs = try! JSONSerialization.jsonObject(with: raw) as! [[String: Any]]

final class Runner: NSObject, WKNavigationDelegate {
  var i = 0
  var web: WKWebView!
  var win: NSWindow!

  func next() {
    guard i < pages.count else { NSApp.terminate(nil); return }
    let p = pages[i]
    var config = configs[i]
    if let path = p.imagePath {
      config["image"] = "data:image/png;base64," + (try! Data(contentsOf: URL(fileURLWithPath: path))).base64EncodedString()
    }
    let json = String(data: try! JSONSerialization.data(withJSONObject: config), encoding: .utf8)!
    let scripts = WKUserContentController()
    scripts.addUserScript(WKUserScript(source: "window.PAGE = \(json);", injectionTime: .atDocumentStart, forMainFrameOnly: true))
    let conf = WKWebViewConfiguration()
    conf.userContentController = scripts
    let rect = NSRect(x: 0, y: 0, width: p.w, height: p.h)
    web = WKWebView(frame: rect, configuration: conf)
    web.navigationDelegate = self
    // WebKit draws only into a window; this one stays off every screen.
    win = NSWindow(contentRect: rect, styleMask: [.borderless], backing: .buffered, defer: false)
    win.contentView = web
    win.setFrameOrigin(NSPoint(x: -20000, y: -20000))
    win.orderBack(nil)
    web.loadFileURL(here.appendingPathComponent(p.page), allowingReadAccessTo: repo)
  }

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    let ready = "for (let n = 0; !window.READY && n < 100; n++) await new Promise(r => setTimeout(r, 50)); await document.fonts.ready; await Promise.all([...document.images].map(i => i.decode())); return [...document.fonts].every(f => f.status !== 'error') && window.READY === true;"
    webView.callAsyncJavaScript(ready, in: nil, in: .page) { result in
      guard case .success(let ok) = result, ok as? Bool == true else { print("FAIL", pages[self.i].out, result); exit(1) }
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { self.snap() }
    }
  }

  func snap() {
    let p = pages[i]
    let conf = WKSnapshotConfiguration()
    conf.rect = NSRect(x: 0, y: 0, width: p.w, height: p.h)
    conf.snapshotWidth = NSNumber(value: p.w)
    web.takeSnapshot(with: conf) { image, error in
      guard let cg = image?.cgImage(forProposedRect: nil, context: nil, hints: nil) else { print("FAIL", p.out, error as Any); exit(1) }
      let ctx = CGContext(data: nil, width: p.w, height: p.h, bitsPerComponent: 8, bytesPerRow: 0,
                          space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
      ctx.interpolationQuality = .high
      ctx.draw(cg, in: CGRect(x: 0, y: 0, width: p.w, height: p.h))
      let out = URL(fileURLWithPath: args[2]).appendingPathComponent(p.out)
      try! FileManager.default.createDirectory(at: out.deletingLastPathComponent(), withIntermediateDirectories: true)
      try! NSBitmapImageRep(cgImage: ctx.makeImage()!).representation(using: .png, properties: [:])!.write(to: out)
      print("drew", p.out, p.w, "x", p.h)
      self.win.orderOut(nil)
      self.i += 1
      self.next()
    }
  }
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let runner = Runner()
DispatchQueue.main.async { runner.next() }
app.run()
