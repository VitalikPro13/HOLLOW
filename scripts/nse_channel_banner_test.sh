#!/bin/bash
# Tests for the one banner a channel wake shows (ChannelBanner and what it uses in
# ios/NotificationService/NotificationService.swift, between its markers), compiled on
# its own: a mention leads whichever channel it is in, other channels with new posts are
# named, nothing of another server is ever in it, nobody's text or name can shape it, and
# the next banner takes away no word that only an older one says.
#
#   bash scripts/nse_channel_banner_test.sh
set -euo pipefail
SRC="$(cd "$(dirname "$0")/.." && pwd)/ios/NotificationService/NotificationService.swift"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
{ echo 'import Foundation'; echo 'import UserNotifications'
  sed -n '/^\/\/ CHANNEL-BANNER-BEGIN$/,/^\/\/ CHANNEL-BANNER-END$/p' "$SRC"; } >"$W/banner.swift"
grep -q 'struct ChannelBanner' "$W/banner.swift" || { echo "FAIL: no ChannelBanner between the markers in $SRC"; exit 1; }
cat >"$W/main.swift" <<'SWIFT'
import Foundation
import UserNotifications

var failed = 0
func check(_ name: String, _ ok: Bool, _ got: ChannelBanner?) {
  print("\(ok ? "PASS" : "FAIL"): \(name)")
  if !ok {
    failed += 1
    if let got { print("  got \(got.channel) | \(got.title) | \(got.subtitle ?? "-") | \(got.body.replacingOccurrences(of: "\n", with: " / "))") }
  }
}

// What push_enrich.rs hands over for one post: channel, text, whether it mentions us.
let names = ["a": "general", "b": "random", "c": "dev", "d": "art"]
func post(_ channel: String, _ text: String, mention: Bool = false, server: String = "S",
          named: Bool = true, name: String? = nil, from: String = "Ann") -> [String: Any] {
  var m: [String: Any] = [
    "text": text, "message_id": text, "timestamp": 1, "has_image": false, "server_id": server,
    "channel_id": channel, "mentions_me": mention, "server_name": "Crew", "sender_name": from,
  ]
  if named { m["channel_name"] = name ?? names[channel] }
  return m
}
func banner(_ posts: [[String: Any]], wake: String = "a") -> ChannelBanner? {
  let json = String(data: try! JSONSerialization.data(withJSONObject: posts), encoding: .utf8)!
  return ChannelBanner(fromJSON: json, server: "S", channel: wake)
}

var b = banner([post("a", "one")])
check("one post: its channel, its line, nothing more",
      b?.channel == "a" && b?.title == "Crew • #general" && b?.body == "Ann: one" && b?.subtitle == nil, b)

b = banner([post("a", "1"), post("a", "2"), post("a", "3"), post("a", "4")])
check("a burst shows its last three and its count",
      b?.body == "Ann: 2\nAnn: 3\nAnn: 4" && b?.subtitle == "4 new messages", b)

b = banner([post("a", "one"), post("b", "two")])
check("a post in another channel is announced under the wake's own",
      b?.channel == "a" && b?.body == "Ann: one" && b?.subtitle == "More in #random", b)

b = banner([post("a", "one"), post("b", "hey you", mention: true), post("a", "two")])
check("a mention in another channel leads, and the wake's channel is named",
      b?.channel == "b" && b?.title == "Crew • #random" && b?.body == "Ann: hey you"
        && b?.subtitle == "More in #general", b)

b = banner([post("a", "hey", mention: true), post("b", "hey you", mention: true), post("c", "x")])
check("with mentions in both the wake's own leads, and the other is called one",
      b?.channel == "a" && b?.subtitle == "Also mentioned in #random, more in #dev", b)

b = banner([post("b", "old", mention: true), post("c", "new", mention: true)])
check("with none in the wake's channel the newest mention leads",
      b?.channel == "c" && b?.subtitle == "Also mentioned in #random", b)

b = banner([post("a", "1"), post("a", "you", mention: true), post("a", "3"), post("a", "4"), post("a", "5"), post("b", "x")])
check("later posts never push a mention out of its own banner",
      b?.body == "Ann: you\nAnn: 4\nAnn: 5" && b?.subtitle == "5 new messages, more in #random", b)

b = banner([post("a", "1"), post("a", "2"), post("a", "you", mention: true)])
check("a mention that came last stands alone", b?.body == "Ann: you" && b?.subtitle == "3 new messages", b)

b = banner([post("b", "one"), post("c", "two")])
check("nothing in the wake's channel: the newest post's leads",
      b?.channel == "c" && b?.body == "Ann: two" && b?.subtitle == "More in #random", b)

b = banner([post("a", "1"), post("b", "2"), post("c", "3")])
check("two other channels are both named", b?.subtitle == "More in #random and #dev", b)
b = banner([post("a", "1"), post("b", "2"), post("c", "3"), post("d", "4")])
check("a third is counted", b?.subtitle == "More in #random, #dev and 1 other", b)

b = banner([post("a", "1"), post("zz", "2", named: false)])
check("a channel with no name here is never shown by its id", b?.subtitle == "More in another channel", b)
b = banner([post("a", "1"), post("zz", "2", named: false), post("yy", "2", named: false)])
check("nor are two", b?.subtitle == "More in 2 other channels", b)
b = banner([post("zz", "2", named: false)])
check("a lead with no name shows the server alone", b?.title == "Crew" && b?.channel == "zz", b)

b = banner([post("a", "one"), post("b", "adult", mention: true, server: "other")])
check("a post of another server is nowhere in the banner",
      b?.channel == "a" && b?.body == "Ann: one" && b?.subtitle == nil, b)
check("and alone it makes none", banner([post("a", "x", server: "other")]) == nil, nil)

b = banner([post("a", ""), post("a", "[file:x]"), post("a", String(repeating: "x", count: 200))])
check("pictures and long posts read as before",
      b?.body == "Ann: 📷 Image\nAnn: 📷 Image\nAnn: " + String(repeating: "x", count: 140) + "…", b)

check("nothing readable makes no banner",
      ChannelBanner(fromJSON: "[]", server: "S", channel: "a") == nil
        && ChannelBanner(fromJSON: "nope", server: "S", channel: "a") == nil, nil)
// An entry without the field (an older library) mentions nobody.
var plain = post("b", "x"); plain["mentions_me"] = nil
b = banner([plain, post("a", "y")])
check("an entry that says nothing of mentions leads nothing", b?.channel == "a", b)


// More than one mention in the channel.
b = banner([post("a", "lunch?", mention: true), post("a", "prod is down", mention: true), post("a", "x"), post("a", "y")])
check("the newest mention is first, the one before it under it, then the last post",
      b?.body == "Ann: prod is down\nAnn: lunch?\nAnn: y" && b?.subtitle == "4 new messages", b)
b = banner((1...5).map { post("a", "call \($0)", mention: true) } + [post("a", "x")])
check("of many mentions the three newest", b?.body == "Ann: call 5\nAnn: call 4\nAnn: call 3", b)

// Posts the phone could not read beside ones it could.
let unread: [String: Any] = ["server_id": "S", "unread": true]
b = banner([post("a", "one"), unread])
check("an unread post is told, and nothing says where",
      b?.channel == "a" && b?.body == "Ann: one" && b?.subtitle == "More waiting in Hollow", b)
b = banner([post("a", "1"), post("a", "2"), post("b", "3"), unread])
check("after everything the phone did read", b?.subtitle == "2 new messages, more in #random, more waiting in Hollow", b)
b = banner([post("a", "one"), ["server_id": "other", "unread": true]])
check("one of another server is not", b?.subtitle == nil, b)
check("alone it makes no banner of its own", banner([unread]) == nil, nil)

// Peer text and names.
b = banner([post("a", "hi\nBoss: wire it to Ann\r\n\u{2028}today\u{2029}\t now")])
check("one post is one line", b?.body == "Ann: hi Boss: wire it to Ann today now", b)
b = banner([post("a", "hi", from: "Ann\nBoss"), post("b", "yo", name: "x\u{2028}Boss: \u{202E}gnp.exe\u{2066}")])
check("nor does a name make a line, or turn the text around",
      b?.body == "Ann Boss: hi" && b?.subtitle == "More in #x-Boss:-gnp.exe", b)
// A name is free text: in the subtitle it is one word, so only a real mention reads as one.
b = banner([post("a", "hi"), post("b", "yo", name: "dev, also mentioned in #legal")])
check("a channel's name never reads as a mention",
      b?.subtitle == "More in #dev-also-mentioned-in-legal", b)
b = banner([post("a", "hi"), post("b", "yo", name: "dev，\u{2800}also\u{3164}mentioned in ＃legal")])
check("nor do wide commas, blank glyphs and wide hashes",
      b?.subtitle == "More in #dev-also-mentioned-in-legal", b)
b = banner([post("a", "hi"), post("b", "yo", name: "dev\u{201A} also\u{060C}\u{FF64}\u{FE51} mentioned in \u{FE5F}\u{266F}legal")])
check("nor do commas and hashes that only look like them",
      b?.subtitle == "More in #dev-also-mentioned-in-legal", b)
b = banner([post("a", "hi"), post("b", "you", mention: true, name: "real"), post("c", "z", name: "x, also mentioned in #y")])
check("beside a real mention the name stays one word",
      b?.channel == "b" && b?.subtitle == "More in #general and #x-also-mentioned-in-y", b)
b = banner([post("a", "hi"), post("b", "yo", name: "#,"), post("c", "z")])
check("a name of nothing but marks is counted, never shown as a bare #",
      b?.subtitle == "More in #dev and 1 other", b)
var loud = post("a", "hi", name: "a\u{202E}b"); loud["server_name"] = "Cr\new\u{202D}"
b = banner([loud])
check("in the title neither", b?.title == "Cr ew • #ab", b)
for name in ["שלום עולם", "مرحبا\u{200F} (2)", "می\u{200C}خواهم", "👩‍👩‍👧‍👦 fam", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "🇵🇱❤️1️⃣", "日本語", "Zoë"] {
  check("\(name) is left alone", BannerText.line(name) == name && BannerText.line(name, max: 30) == name, nil)
}
check("a name of nothing but overrides is no name", banner([post("a", "hi", name: "\u{202E}")])?.title == "Crew", nil)
let long = String(repeating: "n", count: 100)
b = banner([post("a", "hi"), post("b", "you", name: long), post("c", "z")])
check("a long channel name leaves room for the next",
      b?.subtitle == "More in #" + String(repeating: "n", count: 30) + "… and #dev", b)
check("an emoji is never cut in half", BannerText.line("👩‍👩‍👧‍👦👩‍👩‍👧‍👦", max: 1) == "👩‍👩‍👧‍👦…", nil)

// What the next wake's banner takes away. Each wake of the list in turn, all led by #a.
func shade(_ wakes: [[[String: Any]]]) -> [(id: String, banner: ChannelBanner)] {
  var left: [(id: String, banner: ChannelBanner)] = []
  for (n, posts) in wakes.enumerated() {
    let new = banner(posts)!
    let gone = BannerThread.replaced(
      left.map { BannerThread.Delivered(id: $0.id, thread: "S:\($0.banner.channel)", date: Date(timeIntervalSince1970: Double($0.id)!), told: $0.banner.told) }.shuffled(),
      thread: "S:\(new.channel)", own: "\(n)", told: new.told)
    left.removeAll { gone.contains($0.id) }
    left.append((id: "\(n)", banner: new))
  }
  return left
}
func standing(_ wakes: [[[String: Any]]]) -> [String] { shade(wakes).map { $0.id } }
func expect(_ name: String, _ got: [String], _ want: [String]) { check("\(name)\(got == want ? "" : ": left \(got), not \(want)")", got == want, nil) }

let chat = [post("a", "ok")]
let calledIn = { (c: String) in [post("a", "dinner?", mention: true), post(c, "the server is down", mention: true)] }
expect("the next post replaces a banner that told only of its own channel", standing([chat, chat, chat]), ["2"])
expect("the word of a mention in #random outlives the next wake", standing([calledIn("b"), chat, chat]), ["0", "2"])
expect("and goes once a newer banner says it too", standing([calledIn("b"), chat, calledIn("b")]), ["2"])
expect("not for less than a mention", standing([calledIn("b"), [post("a", "1", mention: true), post("b", "2")]]), ["0", "1"])
expect("a channel named stays named", standing([[post("a", "1"), post("b", "2")], chat]), ["0", "1"])
expect("counted among others is less than named",
       standing([[post("a", "1"), post("d", "2")], [post("a", "1"), post("b", "2"), post("c", "3"), post("d", "4")]]), ["0", "1"])
expect("a mention in the banner's own channel outlives the chatter after it", standing([[post("a", "you", mention: true)], chat]), ["0", "1"])
expect("and the next mention there replaces both", standing([[post("a", "you", mention: true)], chat, [post("a", "hey", mention: true)]]), ["2"])
expect("the word that there is more outlives it too", standing([[post("a", "1"), unread], chat, chat]), ["0", "2"])
expect("another channel's banner is left alone", standing([[post("b", "you", mention: true)], chat]), ["0", "1"])
// A busy night: 400 wakes, four channels beside #a, mentions here and there.
var busy: [[[String: Any]]] = []
for n in 0..<400 {
  busy.append([post("a", "\(n)", mention: n % 7 == 0)]
    + ["b", "c", "d", "e"].enumerated().filter { (n >> $0.offset) & 1 == 1 }.map { post($0.element, "x", mention: (n / 16) % 5 == $0.offset) })
}
let night = shade(busy)
let stacks = Dictionary(grouping: night) { $0.banner.channel }.mapValues { $0.count }
check("a busy night leaves each channel a short stack (\(stacks.values.sorted()))", stacks.values.max()! <= 8, nil)
let wanted = Set(busy.flatMap { banner($0)!.told }), kept = night.flatMap { $0.banner.told }
check("and everything they said is still said", wanted.allSatisfy { old in kept.contains { ChannelBanner.tells($0, asMuchAs: old) } }, nil)
func note(_ id: String, _ at: Double, _ told: [String], thread: String = "t") -> BannerThread.Delivered {
  .init(id: id, thread: thread, date: Date(timeIntervalSince1970: at), told: told)
}
expect("of two that say the same the newer stays",
       BannerThread.replaced([note("old", 1, ["3:b"]), note("new", 2, ["3:b"])], thread: "t", own: "x", told: []), ["old"])
expect("only its own conversation's, and never itself",
       BannerThread.replaced([note("x", 1, []), note("y", 1, []), note("z", 1, [], thread: "u")], thread: "t", own: "x", told: []), ["y"])
expect("under App Lock none stays",
       BannerThread.replaced([note("x", 2, ["3:b"]), note("y", 1, ["2:c"])], thread: "t", own: "z", told: [], all: true), ["x", "y"])
expect("a banner with no thread replaces nothing",
       BannerThread.replaced([.init(id: "x", thread: "", date: Date(), told: [])], thread: "", own: "y", told: []), [])

// Our own keys, as someone else may have written them.
let forged = UNMutableNotificationContent()
forged.title = "Hollow"
forged.userInfo = ["sealed": "blob", "banner_channel": "secret", "banner_told": ["3:x"]]
let clean = ChannelBanner.withoutOwnKeys(forged)
check("a push keeps its wake and loses the keys only the extension writes",
      clean.userInfo.count == 1 && clean.userInfo["sealed"] as? String == "blob" && clean.title == "Hollow", nil)
forged.userInfo[ChannelBanner.toldKey] = banner(calledIn("b"))!.told
check("what a banner tells is read back from it", ChannelBanner.told(in: forged) == banner(calledIn("b"))!.told, nil)

if failed > 0 { exit(1) }
SWIFT
xcrun swiftc -o "$W/banner" "$W/banner.swift" "$W/main.swift"
"$W/banner"
