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

    /// The verdict for a sample stamped [time]; [busy] = a frame is being
    /// prepared, or the socket is not open yet.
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

    /// Whether the gate must hold a new frame: one is being prepared, the
    /// socket is not open, or a prepared message already waits behind the one
    /// being written. That last rule bounds a stalled app to two messages and
    /// one frame in the extension instead of a queue of JPEGs.
    static func busy(preparing: Bool, ready: Bool, queuedMessages: Int) -> Bool {
        preparing || !ready || queuedMessages >= 2
    }

    /// The frame's capture time on the host clock (nanoseconds since boot),
    /// which the app stamps the frame with so watchers see the capture's own
    /// spacing, not the jitter of scaling, JPEG, the socket and the decode.
    /// ReplayKit's presentation time when it reads as a recent host-clock
    /// time, else the moment ReplayKit handed the sample over.
    static func captureNs(ptsNs: Int64?, receivedNs: Int64) -> Int64 {
        guard let pts = ptsNs else { return receivedNs }
        let age = receivedNs - pts
        return age >= 0 && age <= 500_000_000 ? pts : receivedNs
    }
}

/// The socket side of the video path: one message being written and at most
/// one waiting behind it, the newest. Preparing the next frame overlaps the
/// write of the last, while a slow reader never makes the frames it gets
/// older than one write.
struct WriterSlot<Message> {
    private(set) var current: Message?
    private(set) var waiting: Message?

    /// [message] is written now when the socket is free (returned), else it
    /// waits; superseded = an older waiting message was dropped for it.
    mutating func submit(_ message: Message) -> (start: Message?, superseded: Bool) {
        if current == nil {
            current = message
            return (message, false)
        }
        let superseded = waiting != nil
        waiting = message
        return (nil, superseded)
    }

    /// The current message is written; returns the next one to write.
    mutating func finish() -> Message? {
        current = waiting
        waiting = nil
        return current
    }
}

/// Inter-frame gaps over one window, as "p50/p90/max" milliseconds: frames
/// at a steady 30 fps read 33/34/34, a stutter shows in p90 and max.
struct GapStats {
    static let capacity = 512
    private var gaps: [Double] = []
    private var last: Double?

    /// A frame at [time] seconds; the first one only starts the series.
    mutating func note(_ time: Double) {
        if let last = last, time >= last, gaps.count < GapStats.capacity {
            gaps.append((time - last) * 1000)
        }
        last = time
    }

    /// The window's gaps, then a new window (the series continues).
    mutating func take() -> String {
        defer { gaps.removeAll(keepingCapacity: true) }
        guard !gaps.isEmpty else { return "-" }
        let sorted = gaps.sorted()
        func at(_ q: Double) -> Int {
            Int(sorted[min(sorted.count - 1, Int(Double(sorted.count - 1) * q + 0.5))].rounded())
        }
        return "\(at(0.5))/\(at(0.9))/\(Int(sorted[sorted.count - 1].rounded()))"
    }
}

/// Sum, count and maximum of one duration, as "avg/max" milliseconds.
struct Durations {
    private var sum = 0.0
    private var count = 0
    private var maxSeconds = 0.0

    mutating func note(_ seconds: Double) {
        sum += seconds
        count += 1
        maxSeconds = max(maxSeconds, seconds)
    }

    var text: String {
        count == 0 ? "-" : String(format: "%.1f/%.1f", sum * 1000 / Double(count), maxSeconds * 1000)
    }
}

/// What the extension did over one window. The watchdog formats it every
/// 5 s whether or not frames flow, so a stall shows WHERE it sits:
/// rk=0 au=0 = ReplayKit sent nothing; pAge growing = preparing a frame
/// hangs; wAge growing = the app stopped reading the video socket.
struct BroadcastStats {
    private(set) var windowStart: Double
    var videoIn = 0
    var audioIn = 0
    var audioFailed = 0
    var audioBytes = 0
    var audioDropped = 0
    var sent = 0
    var paced = 0
    var busy = 0
    var trailing = 0
    var superseded = 0
    var failed = 0
    var bytes = 0
    var prepare = Durations()
    var write = Durations()
    var callback = Durations()
    var sendGaps = GapStats()
    var inputSize = (0, 0)
    var outputSize = (0, 0)

    init(now: Double) {
        windowStart = now
    }

    /// The window's line, then a new window. [prepareAgeSeconds] and
    /// [writeAgeSeconds] = how long the frame being prepared and the message
    /// being written have been at it (0 = none); [memoryMB] is read only
    /// here (a task_info call).
    mutating func takeSummary(now: Double, prepareAgeSeconds: Double, writeAgeSeconds: Double,
                              memoryMB: () -> Int) -> String {
        let span = max(now - windowStart, 0.001)
        let line = String(
            format: "rk=%.1f au=%.1f sent=%.1f trail=%d paced=%d busy=%d sup=%d failed=%d "
                + "prepMs=%@ writeMs=%@ cbMs=%@ gapMs=%@ kb=%d in=%dx%d out=%dx%d pAge=%d wAge=%d "
                + "auKB=%d auDrop=%d auFail=%d memMB=%d",
            Double(videoIn) / span, Double(audioIn) / span, Double(sent) / span,
            trailing, paced, busy, superseded, failed,
            prepare.text, write.text, callback.text, sendGaps.take(),
            sent > 0 ? bytes / sent / 1024 : 0,
            inputSize.0, inputSize.1, outputSize.0, outputSize.1,
            Int(prepareAgeSeconds * 1000), Int(writeAgeSeconds * 1000), audioBytes / 1024, audioDropped, audioFailed,
            memoryMB())
        var next = BroadcastStats(now: now)
        next.sendGaps = sendGaps
        next.inputSize = inputSize
        next.outputSize = outputSize
        self = next
        return line
    }
}
