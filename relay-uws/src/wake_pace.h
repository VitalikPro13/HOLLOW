#pragma once
// A device's DM wakes slow down and never stop (Vitalik, Dec 16 2026). A wake asked for
// inside the device's gap waits for the gap's end, never dropped: the wake that spent the
// gap may have had nothing new behind it (a phone files that one quietly), and the one it
// would swallow may be a real message. The gap is DEBOUNCE for the first FAST_WAKES wakes
// of a WINDOW, then SLOW_GAP, so a phone past its first thirty wakes an hour still hears
// from each conversation every two minutes.
//
// A wake names one sender and a phone's fetch reads only that conversation, so every
// sender waiting at a gap's end gets a wake of its own, at most PER_GAP of them a gap
// (identities are free: a flood of fresh senders cannot multiply wakes). Address shares
// take turns (turns.h), so a friend waits ceil((N + 1) / PER_GAP) gaps at most while
// senders from N other addresses wait on the same device. A stranger can fill this table,
// so each waiting sender is charged to the depositor's address share (fair_share.h) under
// a byte budget, and a device's own full list sheds its heaviest share first: only 31
// other addresses or more waiting at once can shed a friend's single wait.

#include <algorithm>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <map>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include "fair_share.h"
#include "turns.h"
#include "unread.h"

namespace wake_pace {

using Clock = std::chrono::steady_clock;

inline constexpr std::chrono::seconds DEBOUNCE{10};
inline constexpr std::chrono::seconds SLOW_GAP{120};
inline constexpr std::chrono::seconds WINDOW{3600};
inline constexpr uint32_t FAST_WAKES = 30;
inline constexpr size_t PER_GAP = 3;
inline constexpr size_t MAX_WAITING_PER_DEVICE = 32;
inline constexpr size_t MAX_WAITING_BYTES = size_t{16} << 20;
// What a wait holds beside its two ids, measured on the heap of 64-bit glibc.
inline constexpr size_t ENTRY_OVERHEAD = 768;

// What the relay makes of a waiting wake when its turn comes: Drop = the device has been
// back online or lost its token (every wake it waits for goes), Skip = this sender is
// muted or denied, Hold = the device just logged in and may not have read anything yet
// (everything waits on).
enum class Verdict { Send, Skip, Drop, Hold };

struct Wake {
    std::string device;
    std::string sender;
    uint64_t share = 0;  // the depositor's
};
using Wakes = std::vector<Wake>;

class Pace {
public:
    // `sender` deposited for `device`, charged to the depositor's `share`. One already
    // waiting keeps its place. `stamp` is the message's buffered copy (unread.h), 0 for
    // none. The caller checked the device holds a push token.
    void ask(const std::string& device, const std::string& sender, uint64_t share, uint64_t stamp = 0) {
        const std::string k = key(device, sender);
        Device& d = devices_[device];
        if (ledger_.contains(k)) {
            Waiting& w = *find(d, sender);
            w.unread.add(stamp);
            w.fetched_by = Clock::time_point::min();
            ledger_.reweigh(k, weight(device, w));
            shed_over_budget(k);
            return;
        }
        if (d.waiting.size() >= MAX_WAITING_PER_DEVICE) shed_one(device, d);
        d.waiting.push_back({sender, share, ++d.tick, {}, {}, false});
        d.waiting.back().unread.add(stamp);
        ledger_.put(k, share, weight(device, d.waiting.back()));
        waiting_.insert(device);
        shed_over_budget(k);
    }

    // The wakes `device` is owed at `now`: none inside its gap, else up to PER_GAP
    // waiting senders in order.
    template <typename Judge>
    Wakes due(const std::string& device, Clock::time_point now, Judge&& judge) {
        Wakes out;
        auto it = devices_.find(device);
        if (it == devices_.end()) return out;
        flush(it, now, judge, out);
        if (it->second.waiting.empty()) waiting_.erase(device);
        return out;
    }

    // Every device's owed wakes at `now` (the 1 s timer).
    template <typename Judge>
    Wakes due_all(Clock::time_point now, Judge&& judge) {
        Wakes out;
        for (auto w = waiting_.begin(); w != waiting_.end();) {
            auto it = devices_.find(*w);
            if (it != devices_.end()) flush(it, now, judge, out);
            w = (it == devices_.end() || it->second.waiting.empty()) ? waiting_.erase(w) : std::next(w);
        }
        return out;
    }

    // `sender` wrote to a push fetch of `device` just now (ask came first): its wake waits
    // for the fetch to end, if that fetch was written all it waits for.
    void reading(const std::string& device, const std::string& sender, const FetchReading& fetch) {
        if (!fetch.written || !waits(device, sender)) return;
        Waiting& w = *find(devices_.at(device), sender);
        if (w.unread.within(*fetch.written)) w.fetched_by = fetch.until;
    }

    // A push fetch of `device` was sent the copies `read` (sorted): a wake for nothing else
    // waits until `until` for the fetch to end.
    void fetching(const std::string& device, const std::vector<uint64_t>& read, Clock::time_point until) {
        auto it = devices_.find(device);
        if (it == devices_.end()) return;
        for (auto& w : it->second.waiting) {
            if (w.unread.within(read)) w.fetched_by = until;
        }
    }

    // A push fetch of `device` took a copy from `sender` off the queue, read or not, so a
    // restart can no longer tell there that this wait has something unread. By sender: a
    // session that ends stamps its DMs anew, so the stamps here need not name the copy.
    void taken(const std::string& device, const std::string& sender) {
        if (waits(device, sender)) find(devices_.at(device), sender)->taken = true;
    }

    // That fetch is over. `proved` = the phone read it all: a wake for nothing else ends.
    // The pace stays, since a fetch is not the app opening.
    void fetched(const std::string& device, const std::vector<uint64_t>& read, bool proved) {
        auto it = devices_.find(device);
        if (it == devices_.end()) return;
        auto& q = it->second.waiting;
        for (auto w = q.begin(); w != q.end();) {
            w->fetched_by = Clock::time_point::min();
            const size_t before = w->unread.size();
            if (proved && w->unread.take(read)) {
                ledger_.remove(key(device, w->sender));
                w = q.erase(w);
                continue;
            }
            if (w->unread.size() != before) ledger_.reweigh(key(device, w->sender), weight(device, *w));
            ++w;
        }
        if (q.empty()) waiting_.erase(device);
    }

    // Every waiting wake, gap and cap aside: a relay stopping hands them all out, since
    // no snapshot keeps them. The table is not used after it.
    template <typename Judge>
    Wakes stop(Judge&& judge) {
        Wakes out;
        for (const auto& device : waiting_) {
            for (const auto& w : devices_.at(device).waiting) {
                if (judge(device, w.sender) == Verdict::Send) out.push_back({device, w.sender, w.share});
            }
        }
        return out;
    }

    // The device went offline anew: its pace starts over, as the hourly budget always has
    // with each offline stretch, and only the waits whose sender `unread` names, or whose
    // copies a fetch took, stay.
    template <typename Unread>
    void restart(const std::string& device, Unread&& unread) {
        auto it = devices_.find(device);
        if (it == devices_.end()) return;
        Device& d = it->second;
        std::vector<Waiting> kept;
        for (auto& w : d.waiting) {
            if (w.taken || unread(w.sender)) {
                kept.push_back(std::move(w));
            } else {
                ledger_.remove(key(device, w.sender));
            }
        }
        d.waiting = std::move(kept);
        if (d.waiting.empty()) {
            devices_.erase(it);
            waiting_.erase(device);
            return;
        }
        d.woke = false;
        d.count = 0;
    }

    // The device's registrations went: its pace and every wait go.
    void forget(const std::string& device) {
        auto it = devices_.find(device);
        if (it == devices_.end()) return;
        for (const auto& w : it->second.waiting) ledger_.remove(key(device, w.sender));
        devices_.erase(it);
        waiting_.erase(device);
    }

    // A pace nothing waits on and whose window has run out carries nothing (5-min sweep).
    void sweep(Clock::time_point now) {
        for (auto it = devices_.begin(); it != devices_.end();) {
            const Device& d = it->second;
            const bool idle = d.waiting.empty() && (!d.woke || now - d.last >= WINDOW);
            it = idle ? devices_.erase(it) : std::next(it);
        }
    }

    bool woken(const std::string& device) const {
        auto it = devices_.find(device);
        return it != devices_.end() && it->second.woke;
    }
    size_t waiting(const std::string& device) const {
        auto it = devices_.find(device);
        return it == devices_.end() ? 0 : it->second.waiting.size();
    }
    bool waits(const std::string& device, const std::string& sender) const {
        return ledger_.contains(key(device, sender));
    }
    size_t devices() const { return devices_.size(); }
    size_t bytes() const { return ledger_.total(); }

private:
    struct Waiting {
        std::string sender;
        uint64_t share = 0;
        uint64_t asked = 0;  // Device::tick when it came
        Unread unread;
        // min(), never {}: steady-clock zero is boot, so a time just after boot minus a few minutes sits below {}.
        Clock::time_point fetched_by = Clock::time_point::min();  // until then a fetch may be reading it
        bool taken = false;              // a fetch took copies of it off the queue
    };
    struct Device {
        bool woke = false;
        Clock::time_point last{};
        Clock::time_point window_start{};
        uint32_t count = 0;
        std::vector<Waiting> waiting;
        uint64_t tick = 0;  // orders asks and served turns
        Turns<uint64_t> turns;
    };
    using Map = std::unordered_map<std::string, Device>;

    static std::string key(const std::string& device, const std::string& sender) {
        std::string k;
        k.reserve(device.size() + 1 + sender.size());
        k.append(device).push_back('\0');
        k.append(sender);
        return k;
    }

    // The ids once per table that names them.
    static size_t weight(const std::string& device, const Waiting& w) {
        return 4 * device.size() + 2 * w.sender.size() + ENTRY_OVERHEAD + w.unread.weight();
    }

    static std::vector<Waiting>::iterator find(Device& d, const std::string& sender) {
        return std::find_if(d.waiting.begin(), d.waiting.end(), [&](const Waiting& w) { return w.sender == sender; });
    }

    static Clock::duration gap(const Device& d, Clock::time_point now) {
        const bool slow = d.count >= FAST_WAKES && now - d.window_start < WINDOW;
        return slow ? Clock::duration(SLOW_GAP) : Clock::duration(DEBOUNCE);
    }

    static void record(Device& d, Clock::time_point now) {
        if (d.count == 0 || now - d.window_start >= WINDOW) {
            d.window_start = now;
            d.count = 0;
        }
        d.count++;
        d.last = now;
        d.woke = true;
    }

    template <typename Judge>
    void flush(typename Map::iterator it, Clock::time_point now, Judge& judge, Wakes& out) {
        Device& d = it->second;
        if (d.waiting.empty()) return;
        if (d.woke && now - d.last < gap(d, now)) return;
        for (size_t sent = 0; !d.waiting.empty() && sent < PER_GAP;) {
            auto pick = d.waiting.end();
            uint64_t best = 0;
            for (auto c = d.waiting.begin(); c != d.waiting.end(); ++c) {
                if (c->fetched_by > now) continue;
                const uint64_t turn = d.turns.since(c->share, c->asked);
                if (pick == d.waiting.end() || turn < best) {
                    pick = c;
                    best = turn;
                }
            }
            if (pick == d.waiting.end()) break;
            const Verdict v = judge(it->first, pick->sender);
            if (v == Verdict::Hold) return;
            if (v == Verdict::Drop) {
                for (const auto& w : d.waiting) ledger_.remove(key(it->first, w.sender));
                d.waiting.clear();
                break;
            }
            Waiting w = std::move(*pick);
            d.waiting.erase(pick);
            ledger_.remove(key(it->first, w.sender));
            if (v == Verdict::Skip) continue;
            record(d, now);
            d.turns.serve(w.share, ++d.tick);
            out.push_back({it->first, std::move(w.sender), w.share});
            sent++;
        }
        if (d.waiting.empty()) {
            d.turns.clear();
        } else {
            d.turns.forget_until(d.waiting.front().asked);
        }
    }

    void shed_over_budget(const std::string& just_written) {
        while (ledger_.total() > MAX_WAITING_BYTES) {
            auto victim = ledger_.victim_except(just_written);
            if (!victim) break;
            drop_key(*victim);
        }
    }

    // A full list gives up the oldest wait of the share holding the most of it (a tie
    // goes to the higher share id, which the hourly key makes arbitrary).
    void shed_one(const std::string& device, Device& d) {
        std::map<uint64_t, size_t> held;
        for (const auto& w : d.waiting) held[w.share]++;
        uint64_t heaviest = 0;
        size_t most = 0;
        for (const auto& [share, n] : held) {
            if (n >= most) {
                most = n;
                heaviest = share;
            }
        }
        for (auto w = d.waiting.begin(); w != d.waiting.end(); ++w) {
            if (w->share != heaviest) continue;
            ledger_.remove(key(device, w->sender));
            d.waiting.erase(w);
            return;
        }
    }

    void drop_key(const std::string& k) {
        const size_t at = k.find('\0');
        const std::string device = k.substr(0, at), sender = k.substr(at + 1);
        ledger_.remove(k);
        auto it = devices_.find(device);
        if (it == devices_.end()) return;
        auto& q = it->second.waiting;
        for (auto w = q.begin(); w != q.end(); ++w) {
            if (w->sender == sender) {
                q.erase(w);
                break;
            }
        }
        if (q.empty()) waiting_.erase(device);
    }

    Map devices_;
    // Devices with a wake waiting, the only ones the timer walks.
    std::unordered_set<std::string> waiting_;
    FairShare<std::string> ledger_;
};

}  // namespace wake_pace
