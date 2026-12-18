import UserNotifications
import Foundation  // Mach task_info / task_vm_info for the footprint measurement

// Notification Service Extension — rewrites the generic "New message" push banner
// into a rich one showing the sender's real name + avatar.
//
// iOS invokes this for every push that sets `mutable-content: 1` (the sidecar already
// does). It runs in a SEPARATE process/sandbox from the app, so it CANNOT read the
// app's private encrypted DB. Instead it reads a tiny "push hints" cache that the main
// app writes into the shared App Group container (friend peer_id -> name + avatar path).
//
// Privacy: Apple/APNs only ever saw the generic "New message" and one blob sealed to
// this install (AR-26); Rust opens it here. The name, avatar and text are resolved
// on-device, from app-private data and our own relay.
//
// It shows nothing only for a wake known to hold nothing new (`showNothing`), and only
// where the build carries Apple's filtering entitlement; anything it could not read (no
// App Group, no identity there, a locked key file, a missing/corrupt cache, a failed
// fetch) still shows the generic banner.
class NotificationService: UNNotificationServiceExtension {
  // From the build variant via Info.plist; empty (no group) rather than a
  // production id when the key is missing.
  private let appGroupId = Bundle.main.object(forInfoDictionaryKey: "HollowAppGroup") as? String ?? ""

  /// This build's extension is signed with Apple's notification filtering
  /// entitlement (production only), so it may deliver nothing at all.
  static let mayFilter =
    (Bundle.main.object(forInfoDictionaryKey: "HollowNseFiltering") as? String) == "YES"

  var contentHandler: ((UNNotificationContent) -> Void)?
  var bestAttempt: UNMutableNotificationContent?
  /// The push as APNs sent it, our own keys gone, for an install wiped while the
  /// extension ran.
  var original: UNNotificationContent?

  override func didReceive(
    _ request: UNNotificationRequest,
    withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
  ) {
    self.contentHandler = contentHandler
    // Before any path that delivers: whoever wrote the push may have written our own
    // keys into it, and a tap and the next banner trust them.
    let pushed = ChannelBanner.withoutOwnKeys(request.content)
    let content = (pushed.mutableCopy() as! UNMutableNotificationContent)
    self.bestAttempt = content
    self.original = pushed

    guard
      let groupRoot = FileManager.default
        .containerURL(forSecurityApplicationGroupIdentifier: appGroupId)
    else {
      contentHandler(content)
      return
    }

    // No identity in the group is no proof of an empty wake (a group missing from
    // the profile, an app whose data stayed in its own folder): the push as APNs
    // sent it, and nothing written.
    guard identityPresent() else {
      contentHandler(content)
      return
    }
    let wake: [String: String]
    switch openWake(request.content.userInfo, groupRoot) {
    case .opened(let opened):
      wake = opened
    case .refused:
      // Not sealed to this install, altered or replayed: shows nothing;
      // without the filtering entitlement, the generic banner (K3).
      showNothing(contentHandler) { contentHandler(content) }
      return
    case .unreadable:
      // Nothing says it is empty (the key file will not read before the phone's
      // first unlock, or ours but outside the time window): the generic banner.
      contentHandler(content)
      return
    }

    // From here on each banner replaces the older ones of its conversation.
    // The expiry path keeps the plain handler: it must deliver at once, and so
    // does a quiet entry, which must never take an unread banner's place.
    let plainHandler = contentHandler
    // Under App Lock all of them go: a banner from before the lock still quotes.
    let contentHandler = replacingOlder(
      request.identifier, all: appLockOn(groupRoot), contentHandler)

    // Channel pushes (type=channel_wake) take a separate path: server-room
    // fetch + MLS decrypt, "Server • #channel" banner.
    if wake["type"] == "channel_wake" {
      handleChannelWake(
        pushed, wake: wake, content: content, contentHandler: contentHandler,
        plainHandler: plainHandler)
      return
    }

    let senderId = wake["sender"]

    // Thread by person so iOS groups per conversation, on the phone: a sealed
    // wake carries no collapse id, so Apple links none of them. The Dart
    // handler posts under the same thread. Set before any early return so even
    // the generic banner threads correctly.
    if let thread = Self.conversationThread(wake, hintMaster: hintMaster(senderId, groupRoot)) {
      content.threadIdentifier = thread
    }

    guard
      let sender = senderId, !sender.isEmpty,
      let container = FileManager.default
        .containerURL(forSecurityApplicationGroupIdentifier: appGroupId)
    else {
      contentHandler(content)
      return
    }

    // On screen, the live app already has whatever this wake is for: no fetch
    // (it would race the live node), and nothing named.
    if appIsActive(container) {
      log(container, "app active: nothing shown")
      showNothing(plainHandler) { deliverQuiet(content, plainHandler) }
      return
    }

    if appLockOn(container) {
      deliverHidden(content, contentHandler)
      return
    }

    // Must match the writer in PushHintsCache (Dart), which writes to
    // <AppGroupRoot>/push_hints/ — NOT under a "hollow/" subdir. The hints hold
    // friends only: anyone else (our own devices, a friend's device not hinted
    // yet) keeps the generic title and is still fetched, since Rust joins only
    // our own room or an accepted friend's.
    let hintsURL = container
      .appendingPathComponent("push_hints/hints.json")
    if let data = try? Data(contentsOf: hintsURL),
       let map = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
       let entry = map[sender] as? [String: Any] {
      let name = BannerText.line((entry["name"] as? String) ?? "")
      if !name.isEmpty { content.title = name }
      // Tier A baseline body — replaced by real text below if the fetch succeeds.
      content.body = "Sent you a message"

      if let bytes = Self.hintPicture(entry, in: container),
         let attachment = makeAvatarAttachment(bytes) {
        content.attachments = [attachment]
      }
    }

    // ── Tier B: fetch + decrypt the real message text on-device ──────────────
    // PRIVACY: the APNs push carried NO content. We pull the ciphertext from OUR
    // relay (E2EE, fetch-peer mode) and decrypt it here — Apple/Google never see
    // message data. This only runs when the app is NOT active: if the app is
    // alive/backgrounded its live node already receives the message, so a second
    // fetch from the NSE would be redundant and could race the canonical ratchet.
    // When the app is force-killed (the case that matters) the NSE is the SOLE
    // writer, so run_fetch's persist-to-DB is single-writer-safe.
    let dataDir = container.appendingPathComponent("hollow_data").path
    let started = Date()
    // ~25s of the ~30s budget; leaves headroom for delivery. No relay named: Rust
    // dials the one this install uses.
    if let cstr = hollow_push_fetch_and_decrypt(dataDir, "", sender, "", 18, "") {
      defer { hollow_push_string_free(cstr) }
      let json = String(cString: cstr)
      let elapsed = Int(Date().timeIntervalSince(started) * 1000)
      let footMB = currentFootprintMB()
      // PRIVACY: never log the decrypted JSON — it contains message plaintext.
      log(container, "fetch ok in \(elapsed)ms, footprint=\(footMB)MB, jsonLen=\(json.count)")
      if Self.nothingNew(json) {
        // The relay held nothing this phone has not already got (or the sender
        // is a stranger or blocked): no banner claims a message.
        log(container, "fetch found nothing new: nothing shown")
        showNothing(plainHandler) { deliverQuiet(content, plainHandler) }
        return
      }
      if let banner = bannerContent(fromJSON: json) {
        content.body = banner.body
        if let subtitle = banner.subtitle {
          content.subtitle = subtitle
        }
      }
    } else {
      let footMB = currentFootprintMB()
      log(container, "fetch returned NULL, footprint=\(footMB)MB — deliver Tier A")
    }

    // The relay's parked destruction order can wipe this install mid-fetch.
    contentHandler(identityPresent() ? content : pushed)
  }

  /// What Rust made of a push's wake.
  enum WakeOpen {
    case opened([String: String])
    /// Known to hold nothing for this install (AR-26): not sealed to its wake key
    /// set, altered or replayed.
    case refused
    /// Not judged: what that needs could not be read.
    case unreadable
  }

  /// The wake this push carries, opened by Rust. Only string fields are handed over.
  func openWake(_ info: [AnyHashable: Any], _ groupRoot: URL) -> WakeOpen {
    var fields: [String: String] = [:]
    for (key, value) in info {
      if let key = key as? String, let value = value as? String { fields[key] = value }
    }
    guard
      let data = try? JSONSerialization.data(withJSONObject: fields),
      let json = String(data: data, encoding: .utf8)
    else { return .unreadable }
    let dataDir = groupRoot.appendingPathComponent("hollow_data").path
    var status = Int32(HOLLOW_WAKE_UNREADABLE)
    guard let cstr = hollow_push_open_wake(dataDir, json, &status) else {
      return status == Int32(HOLLOW_WAKE_REFUSED) ? .refused : .unreadable
    }
    defer { hollow_push_string_free(cstr) }
    guard
      let out = String(cString: cstr).data(using: .utf8),
      let wake = (try? JSONSerialization.jsonObject(with: out)) as? [String: String]
    else { return .unreadable }
    return .opened(wake)
  }

  // MARK: - Conversation threads

  /// The thread a wake's banners share, on this phone only: the person for a DM
  /// (the hints name the master behind a device), the channel for a channel
  /// wake. Dart posts under the same keys (`iosDmThreads`, `iosChannelThread`).
  static func conversationThread(_ wake: [String: String], hintMaster: String?) -> String? {
    if wake["type"] == "channel_wake" {
      guard let server = wake["server"], !server.isEmpty else { return nil }
      return "\(server):\(wake["channel"] ?? "")"
    }
    guard let sender = wake["sender"], !sender.isEmpty else { return nil }
    if let master = hintMaster, !master.isEmpty { return master }
    return sender
  }

  /// The master the hints name for a sending device, if any.
  private func hintMaster(_ sender: String?, _ groupRoot: URL) -> String? {
    guard
      let sender, !sender.isEmpty,
      let data = try? Data(contentsOf: groupRoot.appendingPathComponent("push_hints/hints.json")),
      let map = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
      let entry = map[sender] as? [String: Any]
    else { return nil }
    return entry["master"] as? String
  }

  /// Wraps the handler so the banner it delivers first removes the older ones of
  /// its conversation (`BannerThread`); a banner with no thread replaces nothing.
  private func replacingOlder(
    _ own: String, all: Bool, _ handler: @escaping (UNNotificationContent) -> Void
  ) -> (UNNotificationContent) -> Void {
    return { content in
      let thread = content.threadIdentifier
      guard !thread.isEmpty else {
        handler(content)
        return
      }
      let center = UNUserNotificationCenter.current()
      center.getDeliveredNotifications { notes in
        let ids = BannerThread.replaced(
          notes.map {
            BannerThread.Delivered(
              id: $0.request.identifier, thread: $0.request.content.threadIdentifier, date: $0.date,
              told: ChannelBanner.told(in: $0.request.content))
          },
          thread: thread, own: own, told: ChannelBanner.told(in: content), all: all)
        if !ids.isEmpty { center.removeDeliveredNotifications(withIdentifiers: ids) }
        handler(content)
      }
    }
  }

  // MARK: - Channel wake (channel push)

  /// Rewrite a channel push: fetch the buffered channel ciphertext from the
  /// relay (server-room fetch mode), decrypt via MLS on-device, and render
  /// "Server • #channel" + "Name: text". A fetch that read nothing falls back to
  /// a generic channel banner.
  private func handleChannelWake(
    _ pushed: UNNotificationContent,
    wake: [String: String],
    content: UNMutableNotificationContent,
    contentHandler: @escaping (UNNotificationContent) -> Void,
    plainHandler: @escaping (UNNotificationContent) -> Void
  ) {
    let server = wake["server"] ?? ""
    let channel = wake["channel"] ?? ""
    let sender = wake["sender"] ?? ""

    // One thread per channel: newer wakes replace its banner on the phone.
    if let thread = Self.conversationThread(wake, hintMaster: nil) {
      content.threadIdentifier = thread
    }
    content.title = "Hollow"
    // The push's mention flag is the SENDER's claim. Only the posts decrypted
    // below may say who was mentioned, and Rust already dropped the ones a
    // mentions-only channel should not show.
    content.body = "New channel messages"

    guard
      !server.isEmpty,
      let container = FileManager.default
        .containerURL(forSecurityApplicationGroupIdentifier: appGroupId)
    else {
      contentHandler(content)
      return
    }

    let dataDirPath = container.appendingPathComponent("hollow_data").path

    // App alive → its live node already shows in-app notifications; nothing
    // fetched, so the MLS state is never raced.
    if appIsActive(container) {
      log(container, "channel wake: app active: nothing shown")
      // A server this phone hides, or may: nothing a tap could open it with.
      if identityPresent()
        && hollow_push_server_hidden(dataDirPath, server) != Int32(HOLLOW_SERVER_SHOWN) {
        content.threadIdentifier = "hollow"
        content.userInfo = [:]
      }
      showNothing(plainHandler) { deliverQuiet(content, plainHandler) }
      return
    }

    if appLockOn(container) {
      deliverHidden(content, contentHandler)
      return
    }

    // A server this phone hides as age-restricted shows nothing; without the
    // filtering entitlement, or when the gate could not be read, a neutral banner
    // with nothing a tap could open it with.
    let hidden = identityPresent()
      ? hollow_push_server_hidden(dataDirPath, server) : Int32(HOLLOW_SERVER_SHOWN)
    if hidden == Int32(HOLLOW_SERVER_HIDDEN) {
      log(container, "channel wake: server hidden on this device, nothing shown")
      content.threadIdentifier = "hollow"
      content.userInfo = [:]
      showNothing(plainHandler) { deliverHidden(content, contentHandler) }
      return
    }
    if hidden != Int32(HOLLOW_SERVER_SHOWN) {
      log(container, "channel wake: age gate unreadable, neutral banner")
      content.threadIdentifier = "hollow"
      content.userInfo = [:]
      deliverHidden(content, contentHandler)
      return
    }

    // No relay named: Rust dials the one this install uses.
    let dataDir = container.appendingPathComponent("hollow_data").path
    let started = Date()
    var shown = false
    if let cstr = hollow_push_fetch_and_decrypt(
      dataDir, "", sender.isEmpty ? server : sender, "", 18, server) {
      defer { hollow_push_string_free(cstr) }
      let json = String(cString: cstr)
      let elapsed = Int(Date().timeIntervalSince(started) * 1000)
      // PRIVACY: never log the decrypted JSON — it contains message plaintext.
      log(container, "channel fetch ok in \(elapsed)ms, footprint=\(currentFootprintMB())MB, jsonLen=\(json.count)")
      if Self.nothingNew(json) {
        // Nothing new, or nothing this channel's setting shows: no banner.
        log(container, "channel fetch found nothing new: nothing shown")
        if identityPresent() && hollow_push_server_age_restricted(dataDir, server) != 0 {
          content.threadIdentifier = "hollow"
          content.userInfo = [:]
        }
        showNothing(plainHandler) { deliverQuiet(content, plainHandler) }
        return
      }
      if let banner = ChannelBanner(fromJSON: json, server: server, channel: channel) {
        content.title = banner.title
        content.body = banner.body
        if let subtitle = banner.subtitle {
          content.subtitle = subtitle
        }
        if banner.channel != channel {
          // It is that channel's banner: its thread, and what a tap opens.
          content.threadIdentifier = "\(server):\(banner.channel)"
          content.userInfo[ChannelBanner.leadKey] = banner.channel
        }
        content.userInfo[ChannelBanner.toldKey] = banner.told
        shown = true
      }
    } else {
      log(container, "channel fetch returned NULL, footprint=\(currentFootprintMB())MB — generic banner")
    }

    // Nothing read of an 18+ server (or one not yet known not to be): a banner that
    // names nothing and leads nowhere, never its generic channel banner.
    if !shown && identityPresent() && hollow_push_server_age_restricted(dataDir, server) != 0 {
      log(container, "channel wake: nothing read of an age-restricted server, neutral banner")
      content.threadIdentifier = "hollow"
      content.userInfo = [:]
      deliverHidden(content, contentHandler)
      return
    }

    contentHandler(identityPresent() ? content : pushed)
  }

  // MARK: - App Lock

  /// The app writes only the `~locked` marker into the hints while App Lock is
  /// on (PushHintsCache): every banner is then the generic one (C-35).
  private func appLockOn(_ container: URL) -> Bool {
    let url = container.appendingPathComponent("push_hints/hints.json")
    guard let data = try? Data(contentsOf: url),
          let map = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    else { return false }
    return (map["~locked"] as? Bool) == true
  }

  /// No name, no text, no avatar, and nothing fetched: the identity is behind
  /// the lock and so is everything it would show.
  private func deliverHidden(
    _ content: UNMutableNotificationContent,
    _ contentHandler: @escaping (UNNotificationContent) -> Void
  ) {
    content.title = "Hollow"
    content.subtitle = ""
    content.body = "New message"
    content.attachments = []
    contentHandler(content)
  }

  /// Nothing on the phone at all where the build holds Apple's filtering
  /// entitlement (empty content drops the push); else [fallback].
  private func showNothing(
    _ handler: @escaping (UNNotificationContent) -> Void, orElse fallback: () -> Void
  ) {
    if Self.mayFilter {
      handler(UNNotificationContent())
    } else {
      fallback()
    }
  }

  /// Into the notification list without lighting the screen or a sound: the
  /// most an extension without Apple's filtering entitlement may withhold.
  static func quiet(_ content: UNMutableNotificationContent) {
    content.interruptionLevel = .passive
    content.sound = nil
  }

  /// A wake with nothing new behind it: the neutral text, quiet, in place of the
  /// conversation's earlier quiet entry so they never stack. Only quiet entries
  /// go (nothing else is passive), never a banner someone has not read.
  private func deliverQuiet(
    _ content: UNMutableNotificationContent,
    _ handler: @escaping (UNNotificationContent) -> Void
  ) {
    Self.quiet(content)
    deliverHidden(content) { quiet in
      let center = UNUserNotificationCenter.current()
      center.getDeliveredNotifications { notes in
        let ids = Self.olderQuiet(
          notes.map {
            (id: $0.request.identifier, thread: $0.request.content.threadIdentifier,
             quiet: $0.request.content.interruptionLevel == .passive)
          },
          thread: quiet.threadIdentifier)
        if !ids.isEmpty { center.removeDeliveredNotifications(withIdentifiers: ids) }
        handler(quiet)
      }
    }
  }

  /// The delivered quiet entries a new one in `thread` replaces.
  static func olderQuiet(
    _ delivered: [(id: String, thread: String, quiet: Bool)], thread: String
  ) -> [String] {
    return delivered.filter { $0.quiet && $0.thread == thread }.map { $0.id }
  }

  /// The fetch reached the relay and read nothing this phone does not already
  /// have: an empty array, never a failure (nil) or anything unreadable.
  static func nothingNew(_ json: String) -> Bool {
    guard let data = json.data(using: .utf8),
          let arr = (try? JSONSerialization.jsonObject(with: data)) as? [Any]
    else { return false }
    return arr.isEmpty
  }

  // MARK: - Tier B helpers

  /// An identity lives in the App Group data root and no wipe waits on it.
  private func identityPresent() -> Bool {
    guard let container = FileManager.default
      .containerURL(forSecurityApplicationGroupIdentifier: appGroupId)
    else { return false }
    let root = container.appendingPathComponent("hollow_data")
    let fm = FileManager.default
    return fm.fileExists(atPath: root.appendingPathComponent("identity.key").path)
      && !fm.fileExists(atPath: root.appendingPathComponent("pending_wipe.marker").path)
  }

  /// True if the app reported itself on screen within the last 10 s (a heartbeat
  /// the app rewrites while resumed and clears when it leaves the screen).
  private func appIsActive(_ container: URL) -> Bool {
    let url = container.appendingPathComponent("push_diag/app_active.txt")
    guard let s = try? String(contentsOf: url, encoding: .utf8),
          let ts = Double(s.trimmingCharacters(in: .whitespacesAndNewlines))
    else { return false }
    return Self.heartbeatFresh(age: Date().timeIntervalSince1970 - ts)
  }

  /// Two of the app's 5 s beats (IosPushHeartbeat): a swipe-kill leaves it at most
  /// this stale. A beat from the future (the clock moved back) proves nothing, or a
  /// stale file would keep every wake silent.
  static func heartbeatFresh(age: Double) -> Bool {
    return age >= 0 && age < 10.0
  }

  /// Rendered banner content from the fetch JSON.
  struct BannerContent {
    let body: String       // multi-line: the last few messages
    let subtitle: String?  // "N new messages" when >1, else nil
    let count: Int         // number of messages this fetch returned
  }

  /// Render the fetch JSON into banner content. JSON is an ARRAY (the relay
  /// replays the buffered messages on join, so one push often yields several):
  /// [{"text","message_id","timestamp","has_image"}].
  ///
  /// Mirrors Android's per-peer card: show the LAST 3 messages as a multi-line
  /// body + an "N new messages" subtitle. The next push for this person REPLACES
  /// this banner (`replacingOlder`), so it reads as a single accumulating card. Image-only / sentinel texts render as "📷 Image".
  /// (Cross-PUSH accumulation beyond one fetch — e.g. messages from two separate
  /// wakeups — is not kept here; each fetch drains the relay buffer, so a single
  /// fetch usually already holds the whole unread burst.)
  private func bannerContent(fromJSON json: String) -> BannerContent? {
    guard let data = json.data(using: .utf8),
          let arr = (try? JSONSerialization.jsonObject(with: data)) as? [[String: Any]],
          !arr.isEmpty else { return nil }

    func line(_ m: [String: Any]) -> String {
      let text = (m["text"] as? String) ?? ""
      let hasImage = (m["has_image"] as? Bool) ?? false
      if text.isEmpty || text.hasPrefix("[file:") { return "📷 Image" }
      let clipped = BannerText.line(text, max: 140)
      return hasImage ? "📷 \(clipped)" : clipped
    }

    let count = arr.count
    // Last up to 3, oldest-first (arr is FIFO from the fetch).
    let lastThree = arr.suffix(3).map(line)
    let body = lastThree.joined(separator: "\n")
    let subtitle = count > 1 ? "\(count) new messages" : nil
    return BannerContent(body: body, subtitle: subtitle, count: count)
  }

  /// Current process physical memory footprint in MB — the metric iOS enforces
  /// the ~24MB NSE cap against (task_vm_info.phys_footprint). Used to validate
  /// that the fetch+crypto path fits before committing to full Tier B.
  private func currentFootprintMB() -> Int {
    var info = task_vm_info_data_t()
    var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
    let kr = withUnsafeMutablePointer(to: &info) {
      $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
        task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
      }
    }
    guard kr == KERN_SUCCESS else { return -1 }
    return Int(info.phys_footprint / (1024 * 1024))
  }

  /// Append a diagnostic line to the App Group log the app's Security-tab export
  /// button reads. Best-effort; never throws into the push path.
  private func log(_ container: URL, _ msg: String) {
    guard identityPresent() else { return }
    let dir = container.appendingPathComponent("push_diag")
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    let url = dir.appendingPathComponent("nse_metrics.log")
    let line = "\(ISO8601DateFormatter().string(from: Date())) [NSE] \(msg)\n"

    // Cap the log so it can't grow unbounded across many pushes: if it exceeds
    // 64KB, keep only the last ~16KB (trim to the next newline) before appending.
    if let attrs = try? FileManager.default.attributesOfItem(atPath: url.path),
       let size = attrs[.size] as? Int, size > 64 * 1024 {
      if let data = try? Data(contentsOf: url) {
        let keep = 16 * 1024
        var start = data.count - keep
        if let nl = data[start...].firstIndex(of: 0x0a) { start = nl + 1 }
        try? data.subdata(in: start..<data.count).write(to: url)
      }
    }

    // The throwing FileHandle calls: the legacy seekToEndOfFile/write raise
    // an exception Swift cannot catch on a write error (a full disk), which
    // would abort the push. A failed line is dropped.
    guard let data = line.data(using: .utf8) else { return }
    if let h = try? FileHandle(forWritingTo: url) {
      defer { try? h.close() }
      do {
        try h.seekToEnd()
        try h.write(contentsOf: data)
      } catch {}
    } else {
      try? data.write(to: url)
    }
  }

  /// The PNG signature: only a file that starts with it is ever attached.
  static let pngSignature: [UInt8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]

  /// The hint's picture as ImageIO may decode it: only `push_hints/<master>.png`
  /// in this group's container, starting with the PNG signature (the app's own
  /// render). Whatever path a hint names, nothing else is read: an older build's
  /// hints named `<master>.img`, the peer's own bytes, and a hint written before
  /// the app's first pass after an update still does. Fails closed.
  static func hintPicture(_ entry: [String: Any], in container: URL) -> Data? {
    guard let master = entry["master"] as? String, !master.isEmpty,
          master.unicodeScalars.allSatisfy({ CharacterSet.alphanumerics.contains($0) && $0.isASCII }),
          let named = entry["avatar"] as? String
    else { return nil }
    let name = "\(master).png"
    guard named.hasSuffix(".png"), (named as NSString).lastPathComponent == name else { return nil }
    let file = container.appendingPathComponent("push_hints", isDirectory: true)
      .appendingPathComponent(name, isDirectory: false)
    guard let bytes = try? Data(contentsOf: file),
          bytes.starts(with: pngSignature)
    else { return nil }
    return bytes
  }

  // UNNotificationAttachment needs a file URL whose extension maps to a known UTI,
  // and it moves the file: the picture goes through a copy in the extension's tmp dir.
  private func makeAvatarAttachment(_ bytes: Data) -> UNNotificationAttachment? {
    let tmp = URL(fileURLWithPath: NSTemporaryDirectory())
      .appendingPathComponent("hollow_avatar_\(UUID().uuidString).png")
    do {
      try bytes.write(to: tmp)
      return try UNNotificationAttachment(identifier: "avatar", url: tmp, options: nil)
    } catch {
      return nil
    }
  }

  // iOS gives the extension ~30s, then calls this. Deliver whatever we have so
  // far (at minimum the original content) — never let the push silently drop.
  override func serviceExtensionTimeWillExpire() {
    let live = identityPresent()
    if live, let container = FileManager.default
      .containerURL(forSecurityApplicationGroupIdentifier: appGroupId) {
      log(container, "serviceExtensionTimeWillExpire — delivering best attempt, footprint=\(currentFootprintMB())MB")
    }
    let content: UNNotificationContent? = live ? bestAttempt : original
    if let handler = contentHandler, let content {
      handler(content)
    }
  }
}

// CHANNEL-BANNER-BEGIN
// What a channel wake's banner says and which banners it replaces. Standing alone, for
// `scripts/nse_channel_banner_test.sh`.

/// Peer text and names as a banner may show them.
enum BannerText {
  /// One line of `text`, cut at `max` characters: every line break and run of spaces is
  /// one space, so nobody's text makes a line that looks like another person's, and the
  /// direction overrides and isolates go. The right-to-left marks stay (ordinary in
  /// Hebrew and Arabic names), as do the joiners emoji are built from.
  static func line(_ text: String, max: Int = .max) -> String {
    var out = String.UnicodeScalarView()
    var gap = false
    for u in text.unicodeScalars {
      switch u.value {
      case 0x202A...0x202E, 0x2066...0x2069: continue
      default: break
      }
      if u.properties.isWhitespace || u.properties.generalCategory == .control {
        gap = true
        continue
      }
      if gap && !out.isEmpty { out.append(" ") }
      gap = false
      out.append(u)
    }
    let line = String(out)
    return line.count > max ? String(line.prefix(max)) + "…" : line
  }

  /// A channel name as one word, for a sentence that names several: every gap (and
  /// every character that draws as one) is a hyphen, and "#" and "," go. A name is free
  /// text, so "dev, also mentioned in #legal" would otherwise read as a mention.
  static func word(_ name: String, max: Int = .max) -> String {
    var out = String.UnicodeScalarView()
    for u in line(name).unicodeScalars {
      switch u.value {
      // # and , with their wide, small and lookalike forms
      case 0x23, 0x2C, 0xFF03, 0xFF0C, 0xFE50, 0x3001, 0x201A, 0xFE5F, 0x266F, 0x060C, 0xFF64, 0xFE51:
        continue
      case 0x20, 0x2800, 0x3164, 0x115F, 0x1160, 0xFFA0, 0x180E, 0x200B: out.append("-")
      default: out.append(u)
      }
    }
    let word = String(out)
    return word.count > max ? String(word.prefix(max)) + "…" : word
  }
}

/// The banners of one conversation, on this phone.
enum BannerThread {
  struct Delivered {
    let id: String
    let thread: String
    let date: Date
    /// What it tells besides its own text (`ChannelBanner.told`).
    let told: [String]
  }

  /// The delivered banners a new one in `thread` replaces: every other banner of that
  /// conversation, ours or the app's, unless it tells something no newer one does (a
  /// mention, posts in another channel), since nothing announces that again. Each one
  /// left tells something of its own, so they are never more than the things to tell.
  /// `all` keeps none.
  static func replaced(
    _ delivered: [Delivered], thread: String, own: String, told: [String], all: Bool = false
  ) -> [String] {
    guard !thread.isEmpty else { return [] }
    var said = told
    var ids: [String] = []
    for note in delivered.filter({ $0.thread == thread && $0.id != own }).sorted(by: { $0.date > $1.date }) {
      if all || note.told.allSatisfy({ old in said.contains { ChannelBanner.tells($0, asMuchAs: old) } }) {
        ids.append(note.id)
      } else {
        said += note.told
      }
    }
    return ids
  }
}

/// The one banner a channel wake shows. Its fetch reads every post waiting in the
/// server, not just the one the push named, and the relay pushes no second time for
/// what it read: so a mention leads whichever channel it is in, and the other
/// channels with new posts are named.
///
/// Rust hands over only posts this person may see and whose channel's setting shows
/// them, names resolved on this phone (`push_enrich.rs`), and one word that there are
/// posts it could not read.
struct ChannelBanner {
  /// The channel it leads with: its thread, and what a tap opens.
  let channel: String
  let title: String
  let body: String
  let subtitle: String?
  /// What it tells besides new posts in its own channel, one "weight:channel" each
  /// (`Weight`), for `BannerThread`.
  let told: [String]

  /// userInfo: the channel a banner leads with when it is not the one the wake names,
  /// for the tap (`_deliverTap` in push_notification_service.dart).
  static let leadKey = "banner_channel"
  /// userInfo: `told`.
  static let toldKey = "banner_told"

  /// `content` without the keys only this extension may write.
  static func withoutOwnKeys(_ content: UNNotificationContent) -> UNNotificationContent {
    let copy = content.mutableCopy() as! UNMutableNotificationContent
    for key in [leadKey, toldKey] { copy.userInfo[key] = nil }
    return copy.copy() as! UNNotificationContent
  }

  static func told(in content: UNNotificationContent) -> [String] {
    return (content.userInfo[toldKey] as? [String]) ?? []
  }

  /// How a banner tells of a channel: counted among others, by name, as a mention.
  private struct Weight: OptionSet {
    let rawValue: Int
    static let named = Weight(rawValue: 1)
    static let mention = Weight(rawValue: 2)
  }

  /// Whether an entry of `told` says at least what `old` does of the same channel.
  static func tells(_ new: String, asMuchAs old: String) -> Bool {
    func split(_ told: String) -> (Weight, Substring)? {
      let parts = told.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
      guard parts.count == 2, let weight = Int(parts[0]) else { return nil }
      return (Weight(rawValue: weight), parts[1])
    }
    guard let new = split(new), let old = split(old) else { return false }
    return new.1 == old.1 && new.0.isSuperset(of: old.0)
  }

  /// Nil when nothing in `json` is a post in `server`, the one the age gate judged.
  init?(fromJSON json: String, server: String, channel wake: String) {
    guard let data = json.data(using: .utf8),
          let all = (try? JSONSerialization.jsonObject(with: data)) as? [[String: Any]]
    else { return nil }
    func text(_ m: [String: Any], _ key: String) -> String { (m[key] as? String) ?? "" }
    func channel(_ m: [String: Any]) -> String { text(m, "channel_id") }
    func mentions(_ m: [String: Any]) -> Bool { (m["mentions_me"] as? Bool) ?? false }

    let here = all.filter { text($0, "server_id") == server }
    let posts = here.filter { !channel($0).isEmpty }
    let unread = here.contains { ($0["unread"] as? Bool) ?? false }
    guard let newest = posts.last else { return nil }
    // The wake's own channel first, among the mentions and again among the rest.
    let mentioned = posts.filter(mentions)
    let lead: String
    if mentioned.contains(where: { channel($0) == wake }) {
      lead = wake
    } else if let mention = mentioned.last {
      lead = channel(mention)
    } else {
      lead = posts.contains { channel($0) == wake } ? wake : channel(newest)
    }
    let entries = posts.filter { channel($0) == lead }

    func line(_ m: [String: Any]) -> String {
      let post = text(m, "text"), name = BannerText.line(text(m, "sender_name"))
      let shown = (post.isEmpty || post.hasPrefix("[file:")) ? "📷 Image" : BannerText.line(post, max: 140)
      return name.isEmpty ? shown : "\(name): \(shown)"
    }
    // Three lines. The newest mention first, so nothing hides it, the mentions before it,
    // then the last posts since; with no mention the last posts, oldest first.
    var lines = Array(entries.suffix(3))
    if let last = entries.lastIndex(where: mentions) {
      let calls = entries.filter(mentions).suffix(3).reversed()
      lines = calls + entries[(last + 1)...].suffix(3 - calls.count)
    }

    let names = Dictionary(posts.map { (channel($0), BannerText.line(text($0, "channel_name"))) }) { old, _ in old }
    var others: [String] = []
    for cid in posts.map(channel) where cid != lead && !others.contains(cid) { others.append(cid) }
    let calling = others.filter { cid in mentioned.contains { channel($0) == cid } }
    let rest = others.filter { !calling.contains($0) }
    var said: [String] = []
    var told: [String] = entries.contains(where: mentions) ? [Self.telling([.named, .mention], lead)] : []
    if entries.count > 1 { said.append("\(entries.count) new messages") }
    for (cids, words, weight) in [(calling, "also mentioned in ", Weight.mention), (rest, "more in ", [])]
    where !cids.isEmpty {
      let (list, named) = Self.list(cids, names)
      said.append(words + list)
      told += cids.map { Self.telling(named.contains($0) ? weight.union(.named) : weight, $0) }
    }
    if unread {
      said.append("more waiting in Hollow")
      told.append(Self.telling([], ""))
    }

    let serverName = BannerText.line(text(entries[0], "server_name")), channelName = names[lead] ?? ""
    self.channel = lead
    self.told = told
    title = (serverName.isEmpty ? "Hollow" : serverName) + (channelName.isEmpty ? "" : " • #\(channelName)")
    body = lines.map(line).joined(separator: "\n")
    let summary = said.joined(separator: ", ")
    subtitle = summary.isEmpty ? nil : summary.prefix(1).uppercased() + summary.dropFirst()
  }

  private static func telling(_ weight: Weight, _ cid: String) -> String { "\(weight.rawValue):\(cid)" }

  /// "#a", "#a and #b", "#a, #b and 2 others", and the channels it names, each cut so one
  /// long name leaves room for the rest. A channel whose name this phone does not hold is
  /// counted, never shown by its id.
  private static func list(_ cids: [String], _ names: [String: String]) -> (String, [String]) {
    let word = { (cid: String) in BannerText.word(names[cid] ?? "", max: 30) }
    let named = Array(cids.filter { !word($0).isEmpty }.prefix(2))
    let shown = named.map { "#" + word($0) }
    let left = cids.count - named.count
    if named.isEmpty { return (left == 1 ? "another channel" : "\(left) other channels", named) }
    if left == 0 { return (shown.joined(separator: " and "), named) }
    return (shown.joined(separator: ", ") + " and " + (left == 1 ? "1 other" : "\(left) others"), named)
  }
}
// CHANNEL-BANNER-END
