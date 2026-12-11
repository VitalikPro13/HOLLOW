// BroadcastFrameMath.swift (the extension's pacer, output size and stats):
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
do {
    var st = BroadcastStats(now: 0)
    var asked = 0
    _ = st.takeSummary(now: 1, every: 5, memoryMB: { asked += 1; return 1 })
    check(asked == 0, "memory is not read before the window is due")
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

// Stats
do {
    var st = BroadcastStats(now: 0)
    for _ in 0..<60 { st.noteReceived() }
    for _ in 0..<25 { st.noteSent(prepareSeconds: 0.008, bytes: 100 * 1024) }
    for _ in 0..<30 { st.notePaced() }
    for _ in 0..<5 { st.noteBusy() }
    st.noteTrailing(2)
    st.inputSize = (1080, 2340)
    st.outputSize = (590, 1280)
    check(st.takeSummary(now: 4.9, every: 5, memoryMB: { 20 }) == nil, "no summary before the window ends")
    let line = st.takeSummary(now: 5, every: 5, memoryMB: { 20 }) ?? ""
    check(line == "rk=12.0 sent=5.0 trail=2 paced=30 busy=5 failed=0 encMs=8.0 kb=100 in=1080x2340 out=590x1280 memMB=20", "summary: \(line)")
    check(st.windowStart == 5, "a summary starts a new window")
    check(st.takeSummary(now: 9, every: 5, memoryMB: { 20 }) == nil, "new window waits again")
}

print(failures == 0 ? "ALL PASS" : "\(failures) FAILED")
exit(failures == 0 ? 0 : 1)
