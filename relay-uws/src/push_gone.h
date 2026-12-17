#pragma once
// Whether a push service's "this token is gone" ends the pushes to it.
//
// FCM and APNs say so only for a token that is dead for good. A UnifiedPush server also
// answers 404 for a moment while it restarts behind its proxy, and the app registers again
// only at its next fresh session, so one such answer must not silence the phone: a second
// one has to come CONFIRM later or more. Past WINDOW the first no longer counts, as nothing
// here hears of the pushes that went through in between.

#include <chrono>
#include <optional>
#include <string>

namespace push_gone {

using Clock = std::chrono::steady_clock;

inline constexpr std::chrono::hours CONFIRM{1};
inline constexpr std::chrono::hours WINDOW{24};

// `first` is kept with the token and starts empty for a newly registered one.
inline bool ends(const std::string& platform, std::optional<Clock::time_point>& first, Clock::time_point now) {
    if (platform != "unifiedpush") return true;
    if (!first || now - *first > WINDOW) {
        first = now;
        return false;
    }
    return now - *first >= CONFIRM;
}

}  // namespace push_gone
