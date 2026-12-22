// BroadcastFrameMath.swift (the extension's pacer, writer slot, output size,
// capture time and stats):
// mode broadcast-math-darwin of packages/flutter_webrtc/linux/test/run_native_tests.sh.
import Foundation

var failures = 0
func check(_ cond: Bool, _ what: String) {
    if cond { print("ok   \(what)") } else { print("FAIL \(what)"); failures += 1 }
}

func sentCount(fps: Double, inputFps: Double, seconds: Double, jitter: Double = 0) -> Int {
    var pacer = FramePacer(fps: fps)
    var sent = 0
    let n = Int(inputFps * seconds)
    for i in 0..<n {
        let j = jitter == 0 ? 0 : (i % 2 == 0 ? jitter : -jitter)
        if pacer.admit(Double(i) / inputFps + j) { sent += 1 }
    }
    return sent
}

// Pacer
check(sentCount(fps: 30, inputFps: 30, seconds: 10) == 300, "30 fps in, 30 out (all frames)")
check(sentCount(fps: 30, inputFps: 30, seconds: 10, jitter: 0.004) == 300, "30 fps with 4 ms jitter keeps every frame")
let s60 = sentCount(fps: 30, inputFps: 60, seconds: 10)
check(s60 >= 299 && s60 <= 301, "60 fps in, 30 out (\(s60))")
let s120 = sentCount(fps: 30, inputFps: 120, seconds: 10)
check(s120 >= 299 && s120 <= 301, "120 fps in, 30 out (\(s120))")
check(sentCount(fps: 30, inputFps: 10, seconds: 10) == 100, "10 fps in (static screen), all 10 out")
do {
    var p = FramePacer(fps: 30)
    _ = p.admit(100.0)
    _ = p.admit(100.034)
    check(p.admit(5.0), "a clock that goes back restarts the schedule")
    check(!p.admit(5.01), "and paces again after the restart")
}
do {
    var p = FramePacer(fps: 30)
    _ = p.admit(0)
    check(p.admit(2.0), "a frame after a 2 s gap is sent")
    check(!p.admit(2.01), "no catch-up burst after a gap")
}

// Trailing edge (review F4): the screen at rest always reaches watchers.
func restingFrameSent(frames: Int, busyAt: Set<Int> = []) -> Int {
    var gate = FrameGate(fps: 30)
    var last = -1
    var held = -1
    for i in 0..<frames {
        switch gate.offer(time: Double(i) / 60.0, busy: busyAt.contains(i)) {
        case .send: last = i
        case .hold: held = i
        }
    }
    if gate.trailingDue(busy: false) { last = held }
    return last
}
check(restingFrameSent(frames: 60) == 59, "60 Hz scroll resting on an odd slot: frame 59 sent")
check(restingFrameSent(frames: 61) == 60, "resting on an even slot: frame 60 sent")
check(restingFrameSent(frames: 60, busyAt: [59]) == 59, "a resting frame refused while busy is sent")
do {
    var gate = FrameGate(fps: 30)
    _ = gate.offer(time: 0, busy: false)
    check(gate.offer(time: 0.0167, busy: false) == .hold, "a paced-out frame is held")
    check(gate.offer(time: 0.0333, busy: false) == .send, "the next slot sends")
    check(!gate.trailingDue(busy: false), "a newer frame sent = nothing trails")
    _ = gate.offer(time: 0.05, busy: false)
    check(!gate.trailingDue(busy: true), "busy at the trailing timer: keep holding")
    check(gate.holding, "still holding after a busy timer")
    check(gate.trailingDue(busy: false), "the re-armed timer sends it")
    check(!gate.trailingDue(busy: false), "and only once")
}
// Output size
let mini = BroadcastFrameMath.outputSize(width: 1080, height: 2340, maxLongEdge: 1280)
check(mini == (590, 1280), "iPhone 13 mini 1080x2340 -> \(mini)")
let land = BroadcastFrameMath.outputSize(width: 2340, height: 1080, maxLongEdge: 1280)
check(land == (1280, 590), "landscape buffer keeps its orientation -> \(land)")
let small = BroadcastFrameMath.outputSize(width: 750, height: 1334, maxLongEdge: 1280)
check(small == (720, 1280), "iPhone 8 750x1334 -> \(small)")
let tiny = BroadcastFrameMath.outputSize(width: 600, height: 1000, maxLongEdge: 1280)
check(tiny == (600, 1000), "never scaled up -> \(tiny)")
let odd = BroadcastFrameMath.outputSize(width: 887, height: 1921, maxLongEdge: 1921)
check(odd.0 % 2 == 0 && odd.1 % 2 == 0, "sides are even -> \(odd)")
check(BroadcastFrameMath.outputSize(width: 0, height: 10, maxLongEdge: 1280) == (0, 0), "empty input")

// Capture time (the app stamps frames with it)
check(BroadcastFrameMath.captureNs(ptsNs: 9_000_000_000, receivedNs: 9_020_000_000) == 9_000_000_000,
      "a host-clock PTS 20 ms old is the capture time")
check(BroadcastFrameMath.captureNs(ptsNs: nil, receivedNs: 7) == 7, "no PTS = the hand-over time")
check(BroadcastFrameMath.captureNs(ptsNs: 1_000, receivedNs: 9_000_000_000) == 9_000_000_000,
      "a PTS on another clock (seconds old) is not trusted")
check(BroadcastFrameMath.captureNs(ptsNs: 9_100_000_000, receivedNs: 9_000_000_000) == 9_000_000_000,
      "a PTS in the future is not trusted")

// Busy: prepare stops while a message already waits (a stalled app holds
// two messages and one frame, never a growing queue).
check(!BroadcastFrameMath.busy(preparing: false, ready: true, queuedMessages: 0), "idle = not busy")
check(!BroadcastFrameMath.busy(preparing: false, ready: true, queuedMessages: 1),
      "one being written = prepare the next")
check(BroadcastFrameMath.busy(preparing: false, ready: true, queuedMessages: 2),
      "one written and one waiting = busy")
check(BroadcastFrameMath.busy(preparing: true, ready: true, queuedMessages: 0), "preparing = busy")
check(BroadcastFrameMath.busy(preparing: false, ready: false, queuedMessages: 0), "socket not open = busy")

// Writer: one in flight, at most the newest waiting.
do {
    var w = WriterSlot<Int>()
    let a = w.submit(1)
    check(a.start == 1 && !a.superseded, "a free socket writes at once")
    let b = w.submit(2)
    check(b.start == nil && !b.superseded, "a busy socket keeps one waiting")
    let c = w.submit(3)
    check(c.start == nil && c.superseded && w.waiting == 3, "a newer message replaces the waiting one")
    check(w.finish() == 3, "the waiting message is written next")
    check(w.finish() == nil && w.current == nil, "then the socket is free")
    check(w.submit(4).start == 4, "and writes the next at once")
}

// Gaps
do {
    var g = GapStats()
    check(g.take() == "-", "no frames, no gaps")
    for i in 0..<31 { g.note(Double(i) / 30.0) }
    check(g.take() == "33/33/33", "steady 30 fps")
    g.note(31.0 / 30.0)
    check(g.take() == "33/33/33", "the series continues across windows")
    g.note(31.0 / 30.0 + 0.1)
    check(g.take() == "100/100/100", "a new window holds only its own gaps")
    var q = GapStats()
    for t in [0.0, 0.01, 0.03, 0.06, 0.1] { q.note(t) }
    check(q.take() == "30/40/40", "percentiles round to the nearest rank")
    var s = GapStats()
    var t = 0.0
    for i in 0..<20 {
        s.note(t)
        t += (i == 10) ? 0.1 : 1.0 / 30.0
    }
    let line = s.take()
    check(line == "33/33/100", "one 100 ms stutter shows as the max: \(line)")
}

// Stats: the watchdog line
do {
    var st = BroadcastStats(now: 0)
    st.videoIn = 300
    st.audioIn = 235
    st.audioBytes = 900 * 1024
    for _ in 0..<150 { st.sent += 1; st.bytes += 100 * 1024; st.prepare.note(0.008) }
    st.prepare.note(0.020)
    st.paced = 140
    st.busy = 5
    st.trailing = 2
    st.superseded = 1
    st.write.note(0.004)
    st.callback.note(0.0002)
    for i in 0..<151 { st.sendGaps.note(Double(i) / 30.0) }
    st.inputSize = (1080, 2340)
    st.outputSize = (590, 1280)
    let line = st.takeSummary(now: 5, prepareAgeSeconds: 0.003, writeAgeSeconds: 0.012,
                              memoryMB: { 20 })
    check(line == "rk=60.0 au=47.0 sent=30.0 trail=2 paced=140 busy=5 sup=1 failed=0 "
        + "prepMs=8.1/20.0 writeMs=4.0/4.0 cbMs=0.2/0.2 gapMs=33/33/33 kb=100 in=1080x2340 "
        + "out=590x1280 pAge=3 wAge=12 auKB=900 auDrop=0 auFail=0 memMB=20", "summary: \(line)")
    check(st.windowStart == 5, "a summary starts a new window")
    let idle = st.takeSummary(now: 10, prepareAgeSeconds: 0, writeAgeSeconds: 0,
                              memoryMB: { 20 })
    check(idle.hasPrefix("rk=0.0 au=0.0 sent=0.0 ") && idle.contains("prepMs=- ")
        && idle.contains("in=1080x2340"), "a stalled window still reports, sizes kept: \(idle)")
}

print(failures == 0 ? "ALL PASS" : "\(failures) FAILED")
exit(failures == 0 ? 0 : 1)
