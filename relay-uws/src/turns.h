#pragma once
// Whose turn it is among the things waiting for one device, by address share: a wait counts
// from when it was asked for or from when its share was last served there, whichever is
// later. So each share goes at most once before anyone already waiting, and no stream of
// entries from one address, however thin or fresh, keeps somebody else's waiting.

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <utility>
#include <vector>

template <typename Stamp>
class Turns {
public:
    // More shares than this since the oldest wait, and the one served longest ago counts as
    // never served: one more turn for an address, never a wait without end.
    static constexpr size_t MAX_SHARES = 32;

    Stamp since(uint64_t share, Stamp asked) const {
        for (const auto& [s, at] : served_) {
            if (s == share) return std::max(asked, at);
        }
        return asked;
    }

    void serve(uint64_t share, Stamp at) {
        for (auto& [s, last] : served_) {
            if (s == share) {
                last = at;
                return;
            }
        }
        if (served_.size() >= MAX_SHARES) {
            served_.erase(std::min_element(served_.begin(), served_.end(),
                                           [](const auto& a, const auto& b) { return a.second < b.second; }));
        }
        served_.emplace_back(share, at);
    }

    // A turn served no later than the oldest wait left was asked for decides nothing more.
    void forget_until(Stamp oldest) {
        served_.erase(std::remove_if(served_.begin(), served_.end(),
                                     [&](const auto& e) { return e.second <= oldest; }),
                      served_.end());
    }
    void clear() { std::vector<std::pair<uint64_t, Stamp>>().swap(served_); }
    size_t size() const { return served_.size(); }

private:
    std::vector<std::pair<uint64_t, Stamp>> served_;
};
