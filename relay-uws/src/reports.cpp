#include "reports.h"
#include "crypto.h"
#include "json.hpp"
#include <sodium.h>
#include <cerrno>
#include <cstdio>
#include <cstring>
#include <ctime>
#include <algorithm>
#include <fstream>
#include <optional>
#include <sstream>
#include <utility>
#include <vector>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

using json = nlohmann::json;

static std::string keyed_hex(const unsigned char* key, const std::string& material,
                             size_t out_len) {
    unsigned char h[crypto_generichash_BYTES_MAX];
    crypto_generichash(h, out_len,
                       reinterpret_cast<const unsigned char*>(material.data()),
                       material.size(), key, ReportsState::SECRET_BYTES);
    return hex_encode(h, out_len);
}

std::string ReportsState::fingerprint(const std::string& reporter,
                                      const std::string& target,
                                      const std::string& category) const {
    std::string material;
    material.reserve(reporter.size() + target.size() + category.size() + 2);
    material += reporter;
    material += '\0';
    material += target;
    material += '\0';
    material += category;
    return keyed_hex(secret, material, 32);
}

// No NUL in this label, while every fingerprint's material has two, so the
// two uses of the key never share an input.
std::string ReportsState::salt_id() const {
    return keyed_hex(secret, "hollow-report-salt-id", 8);
}

std::string ReportsState::secret_path_for(const std::string& reports_path) {
    return reports_path + ".key";
}

// Owner-only, whatever mode the file came with; never follows a link.
static void make_private(const std::string& path) {
    int fd = ::open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0) return;
    ::fchmod(fd, 0600);
    ::close(fd);
}

// `path` as it stands becomes `backup` in one rename: a hard link swapped in, so there is
// never a moment without either name.
static void keep_as_backup(const std::string& path, const std::string& backup) {
    const std::string tmp = backup + ".tmp";
    ::unlink(tmp.c_str());
    if (::link(path.c_str(), tmp.c_str()) != 0) return;
    if (::rename(tmp.c_str(), backup.c_str()) != 0) {
        ::unlink(tmp.c_str());
        return;
    }
    make_private(backup);
}

// Owner-only from creation (never a umask-wide window), then renamed into place; with
// `backup`, the file it replaces is kept there first.
static bool write_private_file(const std::string& path, const void* data, size_t size,
                               const std::string* backup = nullptr) {
    std::string tmp = path + ".tmp";
    ::unlink(tmp.c_str());
    int fd = ::open(tmp.c_str(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) return false;
    const auto* bytes = static_cast<const unsigned char*>(data);
    size_t off = 0;
    bool ok = true;
    while (off < size) {
        ssize_t n = ::write(fd, bytes + off, size - off);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { ok = false; break; }
        off += static_cast<size_t>(n);
    }
    if (ok) ok = ::fsync(fd) == 0;
    ::close(fd);
    if (ok && backup) keep_as_backup(path, *backup);
    if (ok) ok = ::rename(tmp.c_str(), path.c_str()) == 0;
    if (!ok) ::unlink(tmp.c_str());
    return ok;
}

// The key file a relay before 0.13 kept: overwritten with zeros, synced, then removed.
// Its blocks may outlive this on an SSD, which is why its key is never used again.
static void erase_old_key_file(const std::string& path) {
    int fd = ::open(path.c_str(), O_WRONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0 && errno == ENOENT) return;
    if (fd >= 0) {
        struct stat st {};
        if (::fstat(fd, &st) == 0 && S_ISREG(st.st_mode)) {
            static const unsigned char zeros[4096] = {};
            off_t left = st.st_size;
            while (left > 0) {
                const size_t chunk = static_cast<size_t>(std::min<off_t>(left, sizeof(zeros)));
                ssize_t n = ::write(fd, zeros, chunk);
                if (n < 0 && errno == EINTR) continue;
                if (n <= 0) break;
                left -= n;
            }
            ::fsync(fd);
        }
        ::close(fd);
    }
    if (::unlink(path.c_str()) == 0) {
        fprintf(stderr, "[reports] Erased the report key an older relay kept on disk; report dedup starts over\n");
    } else if (errno != ENOENT) {
        fprintf(stderr, "[reports] Cannot remove the old report key file %s\n", path.c_str());
    }
}

// A file that did not parse is kept as `<path>.damaged-<unix secs>[-n]`, owner-only, never
// over an earlier copy: the operator may want its counts back, and only a disk fault or a
// hand edit makes one, never a report. A link, so `path` keeps its name until the caller
// replaces or removes it. False when no copy could be kept.
static bool keep_damaged(const std::string& path) {
    struct stat st {};
    if (::lstat(path.c_str(), &st) != 0 || !S_ISREG(st.st_mode)) return false;
    const std::string base = path + ".damaged-" + std::to_string(static_cast<long long>(::time(nullptr)));
    for (int i = 0; i < 64; i++) {
        const std::string aside = i == 0 ? base : base + "-" + std::to_string(i);
        if (::link(path.c_str(), aside.c_str()) == 0) {
            make_private(aside);
            fprintf(stderr, "[reports] %s did not parse; kept it as %s\n", path.c_str(), aside.c_str());
            return true;
        }
        if (errno != EEXIST) break;
    }
    fprintf(stderr, "[reports] %s did not parse and could not be kept aside\n", path.c_str());
    return false;
}

// A reports file the operator deleted is a reset, so no copy beside it may keep what it
// held. Only a file that is really gone: one this account cannot open is not a reset.
static void remove_reset_copies(const std::string& path) {
    struct stat st {};
    if (::lstat(path.c_str(), &st) == 0 || errno != ENOENT) return;
    const std::string backup = ReportsState::backup_path_for(path);
    bool removed = false;
    for (const std::string& copy : {backup, backup + ".tmp", path + ".tmp"}) {
        if (::unlink(copy.c_str()) == 0) removed = true;
    }
    if (removed) {
        fprintf(stderr, "[reports] %s is gone, so the copies beside it were removed too; the counts start over\n",
                path.c_str());
    }
}

bool ReportsState::adopt_key(const std::string& key) {
    if (key.size() != SECRET_BYTES) return false;
    std::memcpy(secret, key.data(), SECRET_BYTES);
    has_key = true;
    return true;
}

std::string ReportsState::key_bytes() const {
    if (!has_key) return std::string();
    return std::string(reinterpret_cast<const char*>(secret), SECRET_BYTES);
}

void ReportsState::ensure_key() {
    if (has_key) return;
    randombytes_buf(secret, SECRET_BYTES);
    has_key = true;
}

bool ReportsState::is_fingerprint(const std::string& key) {
    return key.size() == 64 &&
           std::all_of(key.begin(), key.end(), [](char c) { return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'); });
}

size_t ReportsState::fingerprints() const { return held.size(); }

void ReportsState::count(const Held& h, bool add) {
    if (h.n == 0) return;
    if (add) {
        counts[h.target][h.category] += h.n;
        return;
    }
    auto t = counts.find(h.target);
    if (t == counts.end()) return;
    auto c = t->second.find(h.category);
    if (c != t->second.end()) {
        c->second -= std::min(c->second, h.n);
        if (c->second == 0) t->second.erase(c);
    }
    if (t->second.empty()) counts.erase(t);
}

void ReportsState::hold(const std::string& key, Held h, uint64_t share) {
    auto [it, fresh] = held.try_emplace(key, std::move(h));
    if (!fresh) return;
    count(it->second, true);
    ledger.put(key, share, ENTRY_BYTES);
}

void ReportsState::drop(const std::string& key) {
    auto it = held.find(key);
    if (it == held.end()) return;
    count(it->second, false);
    held.erase(it);
    ledger.remove(key);
}

void ReportsState::trim(const std::string* spare) {
    while (ledger.total() > budget) {
        std::optional<std::string> v = spare ? ledger.victim_except(*spare) : ledger.victim();
        if (!v) break;
        drop(*v);
        dirty = true;
    }
}

void ReportsState::trim_carried() {
    const size_t keep = carried_budget / ENTRY_BYTES;
    if (carried.size() <= keep) return;
    std::vector<std::pair<uint64_t, const std::string*>> order;
    order.reserve(carried.size());
    for (const auto& [key, h] : carried) order.push_back({h.n, &key});
    std::sort(order.begin(), order.end(),
              [](const auto& a, const auto& b) { return a.first != b.first ? a.first < b.first : *a.second < *b.second; });
    std::vector<std::string> shed;
    for (size_t i = 0; i < carried.size() - keep; i++) shed.push_back(*order[i].second);
    for (const auto& key : shed) {
        auto it = carried.find(key);
        count(it->second, false);
        carried.erase(it);
    }
    dirty = true;
}

void ReportsState::clear_tables() {
    held.clear();
    ledger = FairShare<std::string>();
    counts.clear();
    carried.clear();
}

ReportsState::Read ReportsState::read_file(const std::string& path, size_t& dropped) {
    std::ifstream f(path);
    if (!f.is_open()) return Read::Missing;
    std::stringstream buf;
    buf << f.rdbuf();
    // Counting down: every report weighs the same and the highest share gives way
    // first, so a load past the budget sheds its oldest.
    uint64_t own = ~OWN_SHARE;
    auto share_for = [&](const std::string& key) {
        auto it = adopted_shares.find(key);
        return it != adopted_shares.end() ? it->second : (OWN_SHARE | own--);
    };
    // Counts whose fingerprints this key cannot read, one carried entry per pair.
    auto carry = [&](const std::string& target, const std::string& category, uint64_t n) {
        if (n == 0 || target.empty() || !is_category(category)) return;
        carried.try_emplace(carried_key(target, category), Held{target, category, 0}).first->second.n += n;
    };
    try {
        json j = json::parse(buf.str());
        const int version = j.value("version", 1);
        const bool same_salt = version >= 2 && j.value("salt_id", std::string()) == salt_id();
        if (version >= 3) {
            // Oldest first, so the restored order is the eviction order.
            if (j.contains("reports") && j["reports"].is_array()) {
                for (auto& e : j["reports"]) {
                    if (!e.is_array() || e.size() != 4 || !e[0].is_string() || !e[1].is_string() ||
                        !e[2].is_string() || !e[3].is_number_unsigned()) continue;
                    const std::string key = e[0].get<std::string>();
                    Held h{e[1].get<std::string>(), e[2].get<std::string>(), e[3].get<uint64_t>()};
                    if (is_fingerprint(key)) {
                        if (same_salt) {
                            hold(key, std::move(h), share_for(key));
                        } else {
                            carry(h.target, h.category, h.n);
                            dropped++;
                        }
                    } else if (key == carried_key(h.target, h.category)) {
                        carry(h.target, h.category, h.n);
                    }
                }
            }
        } else {
            // Before 3 the fingerprints named no report, so each keeps dedup alone and
            // the counts are carried.
            if (j.contains("keys") && j["keys"].is_array()) {
                for (auto& k : j["keys"]) {
                    if (!k.is_string()) continue;
                    const std::string key = k.get<std::string>();
                    if (same_salt && is_fingerprint(key)) hold(key, Held{"", "", 0}, share_for(key));
                    else dropped++;
                }
            }
            if (j.contains("counts") && j["counts"].is_object()) {
                for (auto& [target, cats] : j["counts"].items()) {
                    if (!cats.is_object()) continue;
                    for (auto& [cat, n] : cats.items()) {
                        if (n.is_number_unsigned()) carry(target, cat, n.get<uint64_t>());
                    }
                }
            }
        }
    } catch (...) {
        clear_tables();
        dropped = 0;
        return Read::Damaged;
    }
    for (const auto& [key, c] : carried) count(c, true);
    return Read::Loaded;
}

bool ReportsState::load_from_file(const std::string& path) {
    file_path = path;  // set even when absent so the first save creates it
    ensure_key();
    erase_old_key_file(secret_path_for(path));
    clear_tables();
    size_t dropped = 0;
    Read got = read_file(path, dropped);
    file_is_ours = got == Read::Loaded;
    if (got == Read::Missing) remove_reset_copies(path);
    bool recovered = false;
    if (got == Read::Damaged) {
        // The damaged file keeps its name until the recovered table replaces it, so a stop
        // before that write finds the damage and the backup again, never a reset.
        const bool kept = keep_damaged(path);
        const std::string backup = backup_path_for(path);
        got = read_file(backup, dropped);
        if (got == Read::Damaged && keep_damaged(backup)) ::unlink(backup.c_str());
        if (got == Read::Loaded) {
            fprintf(stderr, "[reports] Took the reports back from %s\n", backup.c_str());
            recovered = true;
        } else if (kept) {
            ::unlink(path.c_str());
        }
    }
    adopted_shares.clear();
    if (got != Read::Loaded) return false;
    trim_carried();
    trim(nullptr);
    if (recovered || dropped > 0) {
        // Written before the relay serves anyone: a recovered table is on disk under its own
        // name (the backup untouched) before anything can stop the process, and fingerprints
        // no key here can read leave the disk now, the backup's with them.
        dirty = true;
        if (write_file(false) && dropped > 0) ::unlink(backup_path_for(path).c_str());
    }
    if (dropped > 0) {
        fprintf(stderr, "[reports] Dropped %zu report fingerprint(s) not made with this relay's "
                        "report key; counts kept, a repeat of one of those reports counts again\n",
                dropped);
    }
    fprintf(stderr, "[reports] Loaded %zu report(s) and %zu carried count(s) across %zu reported peer(s)\n",
            held.size(), carried.size(), counts.size());
    return true;
}

void ReportsState::save_if_dirty() {
    if (!dirty || file_path.empty()) return;
    write_file(file_is_ours);
}

uint64_t ReportsState::flush_gap_ms(size_t bytes) {
    const uint64_t paced = static_cast<uint64_t>(bytes / FLUSH_BYTES_PER_SEC) * 1000 +
                           static_cast<uint64_t>(bytes % FLUSH_BYTES_PER_SEC) * 1000 / FLUSH_BYTES_PER_SEC;
    return std::min(FLUSH_MAX_GAP_MS, std::max(FLUSH_MIN_GAP_MS, paced));
}

void ReportsState::flush_if_due(uint64_t now_ms) {
    if (!dirty || file_path.empty()) return;
    if (writes_tried > 0 && now_ms - last_write_ms < flush_gap_ms(last_write_bytes)) return;
    last_write_ms = now_ms;
    save_if_dirty();
}

bool ReportsState::write_file(bool keep_backup) {
    // Counted before the dump, so even a throw waits out the gap.
    writes_tried++;
    std::vector<std::pair<uint64_t, const std::string*>> order;
    order.reserve(held.size());
    for (const auto& [key, h] : held) order.push_back({ledger.last_use(key), &key});
    std::sort(order.begin(), order.end());
    json j;
    j["version"] = FILE_VERSION;
    j["salt_id"] = salt_id();
    json reports = json::array();
    for (const auto& [key, h] : carried) reports.push_back(json::array({key, h.target, h.category, h.n}));
    for (const auto& [use, key] : order) {
        const Held& h = held.at(*key);
        reports.push_back(json::array({*key, h.target, h.category, h.n}));
    }
    j["reports"] = std::move(reports);
    json c = json::object();
    for (const auto& [target, cats] : counts) {
        json cc = json::object();
        for (const auto& [cat, n] : cats) cc[cat] = n;
        c[target] = std::move(cc);
    }
    j["counts"] = std::move(c);

    const std::string body = j.dump(2);
    const std::string backup = backup_path_for(file_path);
    last_write_bytes = body.size();
    const bool ok = write_private_file(file_path, body.data(), body.size(), keep_backup ? &backup : nullptr);
    if (!ok) {
        // Stays dirty, so a path that becomes writable still saves; logged once.
        if (!save_failed_logged) {
            fprintf(stderr, "[reports] Cannot write %s, keeping reports in memory only\n",
                    file_path.c_str());
            save_failed_logged = true;
        }
        return false;
    }
    save_failed_logged = false;
    dirty = false;
    file_is_ours = true;
    // No content logging — the file itself is the operator's view.
    return true;
}

bool ReportsState::is_category(const std::string& category) {
    return category == "spam" || category == "harassment" ||
           category == "illegal_content" || category == "impersonation" ||
           category == "blocked";
}

bool ReportsState::add(const std::string& reporter, const std::string& target,
                       const std::string& category, uint64_t share) {
    ensure_key();
    const std::string key = fingerprint(reporter, target, category);
    if (held.count(key)) {
        ledger.touch(key);
        return false;
    }
    hold(key, Held{target, category, 1}, share);
    trim(&key);
    dirty = true;
    return true;
}
