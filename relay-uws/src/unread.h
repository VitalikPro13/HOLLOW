#pragma once
// The buffered frames behind one waiting wake or held push (their OfflineIndex stamps), so
// it can end when the phone read them all on a wake sent for something else. It ends on
// proof only: anything no fetch can account for leaves it waiting, since a wake with
// nothing behind it costs a banner and a wake not sent may cost a message.

#include <algorithm>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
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
    size_t size() const { return stamps_.size(); }

private:
    static bool has(const std::vector<uint64_t>& read, uint64_t s) { return std::binary_search(read.begin(), read.end(), s); }

    std::vector<uint64_t> stamps_;
    bool unknown_ = false;
};

// What one push fetch's socket was written, in batches with a ping behind each. Written is
// not read: a batch is read once the phone answers its ping or a later one, since a socket
// is read in order. Past either bound a batch is not taken and proves nothing.
class FetchProof {
public:
    using Clock = std::chrono::steady_clock;
    static constexpr size_t MAX_OPEN = 64;  // batches the phone has not answered for
    static constexpr size_t MAX_STAMPS = 8192;  // past a full session ring and offline queue

    // A batch is about to be written: the ping to write behind it.
    std::optional<std::string> wrote(const std::vector<uint64_t>& stamps, Clock::time_point now) {
        if (stamps.empty() || open_.size() >= MAX_OPEN || written_.size() + stamps.size() > MAX_STAMPS) return std::nullopt;
        for (uint64_t s : stamps) {
            // Stamps only rise, so but for a replay behind a live message this appends.
            const auto at = written_.empty() || written_.back() < s ? written_.end()
                                                                    : std::upper_bound(written_.begin(), written_.end(), s);
            written_.insert(at, s);
        }
        open_.push_back({"read:" + std::to_string(next_++), stamps, now});
        return open_.back().ping;
    }
    void answered(std::string_view pong) {
        const auto at = std::find_if(open_.begin(), open_.end(), [&](const Batch& b) { return b.ping == pong; });
        if (at == open_.end()) return;
        for (auto b = open_.begin(); b <= at; ++b) read_.insert(read_.end(), b->stamps.begin(), b->stamps.end());
        open_.erase(open_.begin(), at + 1);
    }
    const std::vector<uint64_t>& written() const { return written_; }  // sorted
    // Sorted here, once at the fetch's end: pongs are free to send, so none may cost a sort.
    std::vector<uint64_t> read() const {
        auto out = read_;
        std::sort(out.begin(), out.end());
        return out;
    }
    // Since when the phone owes an answer; `none` when it owes none. A fetch that hangs is
    // judged by its oldest batch, so messages that keep coming never buy it more time.
    Clock::time_point owes_since(Clock::time_point none) const { return open_.empty() ? none : open_.front().at; }

private:
    struct Batch {
        std::string ping;
        std::vector<uint64_t> stamps;
        Clock::time_point at;
    };
    std::vector<Batch> open_;  // never a deque: every socket holds one of these, and an empty deque allocates
    uint64_t next_ = 0;
    std::vector<uint64_t> written_, read_;
};

// A push fetch is reading a message right now: everything its socket was written, and how
// long a wake for it waits on the fetch. The default is no fetch.
struct FetchReading {
    const std::vector<uint64_t>* written = nullptr;
    std::chrono::steady_clock::time_point until{};
};
