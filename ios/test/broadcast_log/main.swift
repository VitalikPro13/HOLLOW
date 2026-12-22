// BroadcastLog.swift (the screen share extension's diagnostics file): a write
// the disk refuses drops the line instead of aborting the extension (the
// legacy FileHandle calls raise an exception Swift cannot catch, which ended
// the share), and every line asks for an identity and no wipe under way.
// Mode broadcast-log-darwin of packages/flutter_webrtc/linux/test/run_native_tests.sh.
import Foundation

var failures = 0
func check(_ cond: Bool, _ what: String) {
    if cond { print("ok   \(what)") } else { print("FAIL \(what)"); failures += 1 }
}

let fm = FileManager.default
let container = fm.temporaryDirectory.appendingPathComponent("blog-\(getpid())")
let root = container.appendingPathComponent("hollow_data")
let diag = container.appendingPathComponent("push_diag")
let file = diag.appendingPathComponent("broadcast.log")
let identity = root.appendingPathComponent("identity.key")
let marker = root.appendingPathComponent("pending_wipe.marker")
try? fm.removeItem(at: container)
try! fm.createDirectory(at: root, withIntermediateDirectories: true)
try! fm.createDirectory(at: diag, withIntermediateDirectories: true)
fm.createFile(atPath: identity.path, contents: Data("k".utf8))
func size() -> Int { ((try? fm.attributesOfItem(atPath: file.path))?[.size] as? Int) ?? -1 }

BroadcastLog.append("first\n", in: container)
check((try? String(contentsOf: file, encoding: .utf8)) == "first\n", "a line is written")
BroadcastLog.append("second\n", in: container)
check(size() == 13, "and the next appended")

// A write the disk refuses (EFBIG under a file-size limit, SIGXFSZ ignored:
// the same write(2) failure as ENOSPC on a full phone).
signal(SIGXFSZ, SIG_IGN)
var saved = rlimit()
getrlimit(RLIMIT_FSIZE, &saved)
var small = rlimit(rlim_cur: 4096, rlim_max: saved.rlim_max)
setrlimit(RLIMIT_FSIZE, &small)
for i in 0..<100 {
    BroadcastLog.append("[\(i)] stats rk=60.0 au=43.0 sent=30.0 trail=0 paced=150 busy=0 sup=0 prepMs=4.8/9.1\n",
                        in: container)
}
setrlimit(RLIMIT_FSIZE, &saved)
check(size() <= 4096, "a full disk drops lines and the process lives (size \(size()))")

// The wipe rule, asked per line.
let before = size()
fm.createFile(atPath: marker.path, contents: Data())
BroadcastLog.append("during a wipe\n", in: container)
check(size() == before, "nothing is written while a wipe is pending")
try? fm.removeItem(at: marker)
try? fm.removeItem(at: identity)
BroadcastLog.append("no identity\n", in: container)
check(size() == before, "nothing is written without an identity")
fm.createFile(atPath: identity.path, contents: Data("k".utf8))
try? fm.removeItem(at: diag)
BroadcastLog.append("after the wipe removed push_diag\n", in: container)
check(!fm.fileExists(atPath: diag.path), "the folder is never created by a line")

try? fm.removeItem(at: container)
print(failures == 0 ? "ALL PASS" : "\(failures) FAILED")
exit(failures == 0 ? 0 : 1)
