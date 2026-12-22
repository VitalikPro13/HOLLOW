#pragma once
// The app versions the relay's client floor speaks in (old_clients.h): `major.minor` text,
// the way an app names itself in its auth frame (`app`, since 0.16) and the relay names the
// oldest app it admits (`client_floor` on `auth_ok` and `resumed`, CLIENT_FLOOR in the
// one .env). Compared as a rank, major * 1000 + minor, so 0.x ranks as its minor.
// Pinned against the client's reading (node/ws_client.rs) by client_floor_vectors.json.
//
// Header-only and dependency-free: conn_limits.h, auth_frame.h and old_clients.h read it.
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>

namespace client_version {

inline constexpr uint32_t MINORS = 1000;

// The oldest app a relay admits unless its operator says otherwise (CLIENT_FLOOR): 0.15.
inline constexpr uint32_t DEFAULT_FLOOR = 15;
// The lowest floor a relay can hold. An app that names no version counts as 0.14: 0.14 and
// 0.15.0 look alike on the wire, so nothing newer can be proven of it. Apps before 0.14 are
// told apart by their logins and joins (old_clients.h). A floor of 0 admits every app.
inline constexpr uint32_t UNNAMED = 14;

// Strictly `<major>.<minor>`: 1 to 2 digits, a dot, 1 to 3 digits, no leading zeros, nothing
// else (no patch, no sign, no space). Anything else names no version.
inline std::optional<uint32_t> parse(std::string_view text) {
    const size_t dot = text.find('.');
    if (dot == std::string_view::npos) return std::nullopt;
    auto number = [](std::string_view digits, size_t max) -> std::optional<uint32_t> {
        if (digits.empty() || digits.size() > max) return std::nullopt;
        if (digits.size() > 1 && digits.front() == '0') return std::nullopt;
        uint32_t n = 0;
        for (char c : digits) {
            if (c < '0' || c > '9') return std::nullopt;
            n = n * 10 + static_cast<uint32_t>(c - '0');
        }
        return n;
    };
    const auto major = number(text.substr(0, dot), 2);
    const auto minor = number(text.substr(dot + 1), 3);
    if (!major || !minor) return std::nullopt;
    return *major * MINORS + *minor;
}

// An app's own mark (`app`): a version as above, or one with its patch (`0.15.1`), which
// never moves the rank. Anything else names no version.
inline std::optional<uint32_t> parse_app(std::string_view text) {
    const size_t first = text.find('.');
    const size_t second = first == std::string_view::npos ? first : text.find('.', first + 1);
    if (second == std::string_view::npos) return parse(text);
    const auto patch = parse("0." + std::string(text.substr(second + 1)));
    if (!patch) return std::nullopt;
    return parse(text.substr(0, second));
}

inline std::string render(uint32_t rank) {
    return std::to_string(rank / MINORS) + "." + std::to_string(rank % MINORS);
}

}  // namespace client_version
