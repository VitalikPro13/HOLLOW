#pragma once
// A device's DM wakes are paced by a debounce. A wake asked for inside it is held
// until the debounce ends, never dropped: the wake that spent the debounce may have
// had nothing new behind it (a phone files that one quietly), and the one it would
// swallow may be a real message. One held wake per device, naming the FIRST sender
// held (a later depositor, a stranger too, never renames it), so a burst still wakes
// the phone twice at most per debounce. A wake names one sender and a phone's fetch
// reads only that conversation: what the others deposited waits for the app.

#include <chrono>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

namespace wake_pace {

using Clock = std::chrono::steady_clock;

struct Held {
    std::string sender;
    Clock::time_point due;
};

// Keyed by device. Entries exist only for a device with a push token (callers check
// first) and leave at their due time, so the table never outgrows the registrations.
using Table = std::unordered_map<std::string, Held>;

// Whether a wake asked for at `now` falls inside the debounce of one sent at `last`.
inline bool inside(Clock::time_point last, Clock::time_point now, std::chrono::seconds debounce) {
    return now - last < debounce;
}

// Hold the wake until `due`; a later ask inside the same debounce changes nothing.
inline void hold(Table& table, const std::string& device, const std::string& sender, Clock::time_point due) {
    table.emplace(device, Held{sender, due});
}

// A wake naming `sender` just went to `device`, starting a debounce that ends at `next`:
// it covers a held one naming the same sender; one naming another waits for that end, or
// the two would reach the phone a moment apart.
inline void woke(Table& table, const std::string& device, const std::string& sender, Clock::time_point next) {
    auto it = table.find(device);
    if (it == table.end()) return;
    if (it->second.sender == sender) {
        table.erase(it);
    } else {
        it->second.due = next;
    }
}

// The (device, sender) wakes due at `now`, taken out of the table.
inline std::vector<std::pair<std::string, std::string>> take_due(Table& table, Clock::time_point now) {
    std::vector<std::pair<std::string, std::string>> due;
    for (auto it = table.begin(); it != table.end();) {
        if (it->second.due <= now) {
            due.emplace_back(it->first, std::move(it->second.sender));
            it = table.erase(it);
        } else {
            ++it;
        }
    }
    return due;
}

// Every held wake, taken out of the table: a relay stopping sends them at once, since
// the next process never learns of them.
inline std::vector<std::pair<std::string, std::string>> take_all(Table& table) {
    return take_due(table, Clock::time_point::max());
}

}  // namespace wake_pace
