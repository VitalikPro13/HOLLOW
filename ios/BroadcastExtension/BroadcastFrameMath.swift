//
//  BroadcastFrameMath.swift
//  BroadcastExtension
//
//  Pure frame-rate, size and counter logic for SampleUploader, kept free of
//  ReplayKit so it builds and runs in a plain swiftc test on a Mac
//  (ios/test/broadcast_frame_math, run_native_tests.sh broadcast-math-darwin).
//

import Foundation

/// Paces ReplayKit's video samples to a target rate by presentation time.
///
/// ReplayKit hands over frames only when the screen changes, at up to the
/// panel rate; a fixed "every Nth frame" rule turned 30 fps into 10.
struct FramePacer {
    let interval: Double
    private var nextDue: Double?
    private var lastSent: Double?

    init(fps: Double) {
        interval = 1.0 / fps
    }

    /// True when the sample stamped [time] (seconds) should be sent.
    mutating func admit(_ time: Double) -> Bool {
        // A clock that went back (a paused broadcast) starts the schedule over.
        if let last = lastSent, time < last { nextDue = nil }
        // A quarter interval of slack: 30 fps stamps jitter around 33 ms.
        if let due = nextDue, time < due - interval / 4 { return false }
        if let due = nextDue, time < due + interval {
            nextDue = due + interval
        } else {
            // After a gap the schedule restarts here, never a catch-up burst.
            nextDue = time + interval
        }
        lastSent = time
        return true
    }
}

/// Pacing plus the trailing edge. ReplayKit sends nothing once the screen is
/// still, so a frame refused (paced out, or busy) is held and sent when no
/// newer frame was sent for one interval: the screen at rest always reaches
/// watchers.
struct FrameGate {
    enum Verdict { case send, hold }

    private var pacer: FramePacer
    private(set) var holding = false

    init(fps: Double) {
        pacer = FramePacer(fps: fps)
    }

    var interval: Double { pacer.interval }

    /// The verdict for a sample stamped [time]; [busy] = a frame is in flight.
    mutating func offer(time: Double, busy: Bool) -> Verdict {
        if !busy && pacer.admit(time) {
            holding = false
            return .send
        }
        holding = true
        return .hold
    }

    /// The trailing timer, one interval after the newest held frame: true =
    /// send the held frame now. While busy it keeps holding (re-arm).
    mutating func trailingDue(busy: Bool) -> Bool {
        guard holding, !busy else { return false }
        holding = false
        return true
    }
}

enum BroadcastFrameMath {
    /// The size a frame is sent at: long edge at most [maxLongEdge], never
    /// scaled up, both sides even (the encoder's 4:2:0 planes need it).
    static func outputSize(width: Int, height: Int, maxLongEdge: Int) -> (Int, Int) {
        guard width > 0, height > 0, maxLongEdge > 0 else { return (0, 0) }
        let long = max(width, height)
        let scale = min(1.0, Double(maxLongEdge) / Double(long))
        func even(_ v: Double) -> Int { max(2, Int(v.rounded()) & ~1) }
        return (even(Double(width) * scale), even(Double(height) * scale))
    }
}

/// What the extension did over a window, sent to the app as one header so a
/// single debug log from the app shows where frames were lost.
struct BroadcastStats {
    private(set) var windowStart: Double
    private var received = 0
    private var sent = 0
    private var paced = 0
    private var busy = 0
    private var failed = 0
    private var trailing = 0
    private var prepareSeconds = 0.0
    private var bytes = 0
    var inputSize = (0, 0)
    var outputSize = (0, 0)

    init(now: Double) {
        windowStart = now
    }

    mutating func noteReceived() { received += 1 }
    mutating func notePaced() { paced += 1 }
    mutating func noteBusy() { busy += 1 }
    mutating func noteFailed() { failed += 1 }
    mutating func noteTrailing(_ count: Int) { trailing += count }
    mutating func noteSent(prepareSeconds seconds: Double, bytes count: Int) {
        sent += 1
        prepareSeconds += seconds
        bytes += count
    }

    /// The summary once [every] seconds have passed since the window began,
    /// which then starts a new window; nil before that. [memoryMB] is asked
    /// only then (a task_info call).
    mutating func takeSummary(now: Double, every: Double, memoryMB: () -> Int) -> String? {
        let span = now - windowStart
        guard span >= every, span > 0 else { return nil }
        let line = String(
            format: "rk=%.1f sent=%.1f trail=%d paced=%d busy=%d failed=%d encMs=%.1f kb=%d in=%dx%d out=%dx%d memMB=%d",
            Double(received) / span, Double(sent) / span, trailing, paced, busy, failed,
            sent > 0 ? prepareSeconds * 1000 / Double(sent) : 0,
            sent > 0 ? bytes / sent / 1024 : 0,
            inputSize.0, inputSize.1, outputSize.0, outputSize.1, memoryMB())
        self = BroadcastStats(now: now)
        return line
    }
}
