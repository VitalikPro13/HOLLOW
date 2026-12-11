//
//  BroadcastLog.swift
//  BroadcastExtension
//
//  The extension's own diagnostics: lifecycle lines and a stats line every
//  5 s, appended to push_diag/broadcast.log in the App Group, which the app's
//  Export debug logs includes (the extension has no route into
//  hollow_debug.log, and its in-band stats header stops with the frames it
//  rides on, exactly when a stall needs explaining). Counters and timings
//  only: no names, ids or content. The wipe removes push_diag whole.
//

import Foundation
import QuartzCore

final class BroadcastLog {
    private static let maxBytes = 256 * 1024
    private static let keepBytes = 128 * 1024

    private let queue = DispatchQueue(label: "com.anonlisten.hollow.broadcast.log")
    private let container: URL?

    convenience init(appGroup: String) {
        self.init(container: FileManager.default
            .containerURL(forSecurityApplicationGroupIdentifier: appGroup))
    }

    /// [container] = the App Group root (nil = log to the console only).
    init(container: URL?) {
        self.container = container
        guard let container = container, BroadcastLog.mayWrite(in: container) else { return }
        try? FileManager.default.createDirectory(
            at: container.appendingPathComponent("push_diag"), withIntermediateDirectories: true)
    }

    /// Appends one line, stamped like hollow_debug.log (unix seconds) so the
    /// two files line up. Never blocks the caller.
    func write(_ message: String) {
        NSLog("[HollowBroadcast] %@", message)
        guard let container = container else { return }
        let line = String(format: "[%.3f] [EXT] %@\n", Date().timeIntervalSince1970, message)
        queue.async {
            BroadcastLog.append(line, in: container)
        }
    }

    /// Same rule as the notification extension, asked before every line
    /// since a broadcast outlives a wipe started meanwhile: no identity
    /// (never set up, or a wipe under way) = nothing written.
    static func mayWrite(in container: URL) -> Bool {
        let fm = FileManager.default
        let root = container.appendingPathComponent("hollow_data")
        return fm.fileExists(atPath: root.appendingPathComponent("identity.key").path)
            && !fm.fileExists(atPath: root.appendingPathComponent("pending_wipe.marker").path)
    }

    /// One line into push_diag/broadcast.log. Any failure (a full disk) drops
    /// the line: diagnostics must never take the share down, and the legacy
    /// FileHandle calls raise an exception Swift cannot catch. The folder is
    /// never created here (the wipe removes it; only the app makes it again).
    static func append(_ line: String, in container: URL) {
        guard mayWrite(in: container), let data = line.data(using: .utf8) else { return }
        let url = container.appendingPathComponent("push_diag")
            .appendingPathComponent("broadcast.log")
        let fm = FileManager.default
        if let size = (try? fm.attributesOfItem(atPath: url.path))?[.size] as? Int,
           size > maxBytes, let old = try? Data(contentsOf: url) {
            var start = old.count - keepBytes
            if let newline = old[start...].firstIndex(of: 0x0a) { start = newline + 1 }
            try? old.subdata(in: start..<old.count).write(to: url)
        }
        do {
            let handle = try FileHandle(forWritingTo: url)
            defer { try? handle.close() }
            try handle.seekToEnd()
            try handle.write(contentsOf: data)
        } catch {
            guard fm.fileExists(atPath: url.deletingLastPathComponent().path),
                  !fm.fileExists(atPath: url.path) else { return }
            try? data.write(to: url)
        }
    }
}

/// The counters every part of the extension adds to, and the watchdog that
/// writes them out every [every] seconds on its own queue, frames or not.
final class BroadcastMonitor {
    private let lock = NSLock()
    private var stats = BroadcastStats(now: CACurrentMediaTime())
    private var prepareStartedAt: Double?
    private var writeStartedAt: Double?
    private var header: String?
    private let timer: DispatchSourceTimer
    private let log: BroadcastLog
    // A dispatch source must be resumed before it is released (or it traps).
    private var resumed = false

    init(log: BroadcastLog, every: Double = 5) {
        self.log = log
        timer = DispatchSource.makeTimerSource(
            queue: DispatchQueue(label: "com.anonlisten.hollow.broadcast.watchdog"))
        timer.schedule(deadline: .now() + every, repeating: every, leeway: .milliseconds(200))
        timer.setEventHandler { [weak self] in self?.tick() }
    }

    deinit {
        if !resumed { timer.resume() }
        timer.cancel()
    }

    /// Called once, when the broadcast starts.
    func start() {
        lock.lock()
        stats = BroadcastStats(now: CACurrentMediaTime())
        let first = !resumed
        resumed = true
        lock.unlock()
        if first { timer.resume() }
    }

    /// The last window's line, then no more.
    func stop() {
        tick()
        timer.cancel()
    }

    /// Changes the window's counters; held only around [body].
    func update(_ body: (inout BroadcastStats) -> Void) {
        lock.lock()
        body(&stats)
        lock.unlock()
    }

    func prepareStarted(at time: Double) {
        lock.lock()
        prepareStartedAt = time
        lock.unlock()
    }

    func prepareFinished() {
        lock.lock()
        prepareStartedAt = nil
        lock.unlock()
    }

    func writeStarted(at time: Double) {
        lock.lock()
        writeStartedAt = time
        lock.unlock()
    }

    func writeFinished(at time: Double) {
        lock.lock()
        if let started = writeStartedAt { stats.write.note(time - started) }
        writeStartedAt = nil
        lock.unlock()
    }

    /// The last watchdog line, once, for the next frame to carry to the app
    /// (which logs it into hollow_debug.log beside its own numbers).
    func takeHeader() -> String? {
        lock.lock()
        defer { lock.unlock() }
        let line = header
        header = nil
        return line
    }

    private func tick() {
        let memory = BroadcastMonitor.footprintMB()
        let now = CACurrentMediaTime()
        lock.lock()
        let line = stats.takeSummary(
            now: now, prepareAgeSeconds: prepareStartedAt.map { now - $0 } ?? 0,
            writeAgeSeconds: writeStartedAt.map { now - $0 } ?? 0, memoryMB: { memory })
        header = line
        lock.unlock()
        log.write("stats \(line)")
    }

    /// The extension's memory footprint, the figure iOS holds to its limit.
    private static func footprintMB() -> Int {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(
            MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
        let result = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        return result == KERN_SUCCESS ? Int(info.phys_footprint / (1024 * 1024)) : -1
    }
}
