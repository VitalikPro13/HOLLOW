#pragma once
// The buffered frames behind one waiting wake or held push (their OfflineIndex stamps), so
// it can end when the phone read them all on a wake sent for something else. It ends on
// proof only: anything no fetch can account for leaves it waiting, since a wake with
// nothing behind it costs a banner and a wake not sent may cost a message.

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <vector>

class Unread {
public:
    // Past the copies the relay buffers for one device and kind, an older one is gone anyway.
    static constexpr size_t MAX = 64;

    // `stamp` 0 = the message has no copy here (a post that lives in a topic ring or sync).
    void add(uint64_t stamp) {
        if (stamp == 0 || stamps_.size() >= MAX) {
            unknown_ = true;
        } else {
            stamps_.push_back(stamp);
        }
    }
    // Whether `read`, sorted, covers every message behind the wake.
    bool within(const std::vector<uint64_t>& read) const {
        return !unknown_ && std::all_of(stamps_.begin(), stamps_.end(), [&](uint64_t s) { return has(read, s); });
    }
    // Takes what was read away; true when nothing is left to wake for.
    bool take(const std::vector<uint64_t>& read) {
        stamps_.erase(std::remove_if(stamps_.begin(), stamps_.end(), [&](uint64_t s) { return has(read, s); }), stamps_.end());
        return !unknown_ && stamps_.empty();
    }
    void clear() {
        std::vector<uint64_t>().swap(stamps_);
        unknown_ = false;
    }
    // Twice the stamps: a vector may hold as much again unused.
    size_t weight() const { return 2 * stamps_.size() * sizeof(uint64_t); }

private:
    static bool has(const std::vector<uint64_t>& read, uint64_t s) { return std::binary_search(read.begin(), read.end(), s); }

    std::vector<uint64_t> stamps_;
    bool unknown_ = false;
};
