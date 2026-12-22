// BroadcastSocketConnection.swift (the extension's socket client): every
// connection reports its output stream open, so its uploader starts writing.
// Opened from the caller's thread while the network thread was still
// scheduling the streams, .openCompleted was lost now and then, and that
// share never sent a byte on the socket (a17-share2: a whole share without
// audio). It also never writes into a full socket. Mode broadcast-socket-darwin of
// packages/flutter_webrtc/linux/test/run_native_tests.sh.
import Foundation

var failures = 0
func check(_ cond: Bool, _ what: String) {
    if cond { print("ok   \(what)") } else { print("FAIL \(what)"); failures += 1 }
}

let dir = FileManager.default.temporaryDirectory
    .appendingPathComponent("bsock-\(getpid())").path
try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
let path = dir + "/s"
unlink(path)

// The app's side: a plain listener that accepts and keeps every connection.
let server = socket(AF_UNIX, SOCK_STREAM, 0)
var addr = sockaddr_un()
addr.sun_family = sa_family_t(AF_UNIX)
_ = withUnsafeMutablePointer(to: &addr.sun_path.0) { ptr in
    path.withCString { strncpy(ptr, $0, 100) }
}
let bound = withUnsafePointer(to: &addr) {
    $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        bind(server, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
    }
}
check(bound == 0 && listen(server, 64) == 0, "test listener up")
var accepted: [Int32] = []
let acceptLock = NSLock()
Thread.detachNewThread {
    while true {
        let fd = accept(server, nil, nil)
        if fd < 0 { return }
        acceptLock.lock()
        accepted.append(fd)
        acceptLock.unlock()
    }
}

let rounds = 40
var opened = 0
var connections: [BroadcastSocketConnection] = []
for _ in 0..<rounds {
    guard let connection = BroadcastSocketConnection(filePath: path) else { continue }
    let signal = DispatchSemaphore(value: 0)
    connection.didOpen = { signal.signal() }
    guard connection.open() else { continue }
    if signal.wait(timeout: .now() + 2) == .success { opened += 1 }
    connections.append(connection)
}
check(opened == rounds, "every connection reports its output stream open (\(opened)/\(rounds))")

// A full socket (the app stopped reading): writing only while
// hasSpaceAvailable never blocks the writer, and the space event resumes it
// once the app reads. A write into a full socket waits for the reader, which
// froze the extension's write queue while prepared frames piled up behind it.
do {
    acceptLock.lock()
    let before = accepted.count
    acceptLock.unlock()
    guard let c = BroadcastSocketConnection(filePath: path, sendBufferBytes: 128 * 1024) else {
        check(false, "full-socket connection")
        exit(1)
    }
    let opened = DispatchSemaphore(value: 0)
    c.didOpen = { opened.signal() }
    _ = c.open()
    _ = opened.wait(timeout: .now() + 2)
    var appFd: Int32 = -1
    for _ in 0..<200 {
        acceptLock.lock()
        if accepted.count > before { appFd = accepted[before] }
        acceptLock.unlock()
        if appFd >= 0 { break }
        usleep(10_000)
    }
    var receive: Int32 = 128 * 1024
    setsockopt(appFd, SOL_SOCKET, SO_RCVBUF, &receive, socklen_t(4))
    let spaceLock = NSLock()
    var spaceEvents = 0
    c.streamHasSpaceAvailable = { spaceLock.lock(); spaceEvents += 1; spaceLock.unlock() }

    let writer = DispatchQueue(label: "writer")
    let chunk = [UInt8](repeating: 7, count: 49152)
    let filled = DispatchSemaphore(value: 0)
    var total = 0
    writer.async {
        while c.hasSpaceAvailable && total < 8 * 1024 * 1024 {
            let n = chunk.withUnsafeBufferPointer {
                c.writeToStream(buffer: $0.baseAddress!, maxLength: chunk.count)
            }
            if n <= 0 { break }
            total += n
        }
        filled.signal()
    }
    let neverBlocked = filled.wait(timeout: .now() + 3) == .success
    check(neverBlocked && total > 0 && total < 8 * 1024 * 1024,
          "writing only while there is space never blocks (\(total) bytes queued)")
    check(neverBlocked && !c.hasSpaceAvailable, "a full socket reports no space")

    spaceLock.lock()
    spaceEvents = 0
    spaceLock.unlock()
    var sink = [UInt8](repeating: 0, count: 65536)
    var drained = 0
    while drained < total {
        let r = read(appFd, &sink, sink.count)
        if r <= 0 { break }
        drained += r
    }
    var resumed = false
    for _ in 0..<200 {
        spaceLock.lock()
        resumed = spaceEvents > 0
        spaceLock.unlock()
        if resumed { break }
        usleep(10_000)
    }
    check(resumed && c.hasSpaceAvailable, "the app reading raises a space event")
    c.close()
}

for connection in connections { connection.close() }
unlink(path)
print(failures == 0 ? "ALL PASS" : "\(failures) FAILED")
exit(failures == 0 ? 0 : 1)
