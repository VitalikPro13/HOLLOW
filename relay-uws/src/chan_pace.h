#pragma once
// A device's channel pushes slow down and never stop (Vitalik, Dec 16 2026). Per
// (device, server) a post that is no mention pushes once per FIRST_GAP for the first
// FIRST_PUSHES pushes, then once per LATER_GAP, until the app joins that server room again;
// a mention pushes once per MENTION_GAP; any two pushes to one device are ANY_GAP apart. A
// post inside a gap is HELD, the latest one per (device, server) standing in for those
// before it (a held mention gives way only to another mention), and pushed when the gap
// ends, so the last post of a burst always notifies. A channel wake's fetch reads the
// whole server room, so one push a server covers every post waiting there.
//
// When several are ready, address shares take turns (turns.h), a mention counted as ready
// MENTION_HEAD earlier. That head start is bounded because the sender sets the mention
// bit: while servers written from N other addresses hold pushes on the same device, a post
// goes MENTION_HEAD + ANY_GAP * (N + 1) after its own gap at the latest, whatever they
// send, for N up to 32 (the writers an entry remembers); past that it goes later, never not.
//
// A stranger can make entries here for any device holding a token (0x09 from a room it
// made), so each (device, server) is charged to its writer's address share (fair_share.h)
// under a byte budget, and a device's own full set of servers sheds its heaviest share
// first, never by age.

#include <algorithm>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include "fair_share.h"
#include "turns.h"
#include "unread.h"

namespace chan_pace {

using Clock = std::chrono::steady_clock;

inline constexpr std::chrono::seconds FIRST_GAP{120};
inline constexpr std::chrono::seconds LATER_GAP{600};
inline constexpr std::chrono::seconds MENTION_GAP{10};
inline constexpr std::chrono::seconds ANY_GAP{5};
// Enough for a mention to pass a burst of posts that became ready with it, and short beside
// the gaps a post waits anyway, since a stranger can claim it for every push he asks for.
inline constexpr std::chrono::seconds MENTION_HEAD{30};
inline constexpr uint32_t FIRST_PUSHES = 3;
// A server no push went out for this long starts over (a phone that never comes back).
inline constexpr std::chrono::hours IDLE{24};
inline constexpr size_t MAX_SERVERS_PER_TARGET = 256;
inline constexpr size_t MAX_BYTES = size_t{64} << 20;
// What a (device, server) holds beside its strings, measured on the heap of 64-bit glibc.
inline constexpr size_t ENTRY_OVERHEAD = 1152;

struct Post {
    std::string channel;
    std::string sender;
    bool mention = false;
};

struct Push {
    std::string target;
    std::string server;
    Post post;
    uint64_t share = 0;  // the writer's
};

// What the relay makes of a held push when its turn comes: Drop = the device has been back
// online or lost its token (every push it holds goes), Skip = its settings no longer want
// this one or its sender is denied, Hold = the device just logged in and may not have
// joined its rooms yet (everything waits on).
enum class Verdict { Send, Skip, Drop, Hold };

class Pace {
public:
    // A post in `server` asks to push `target`, charged to the writer's `share`. The
    // caller checked the token and the device's settings. `stamp` is the post's buffered
    // copy (unread.h), 0 for none.
    void ask(const std::string& target, const std::string& server, Post post, uint64_t share,
             Clock::time_point now, uint64_t stamp = 0) {
        const std::string k = key(target, server);
        Target& t = targets_[target];
        auto sit = t.servers.find(server);
        if (sit == t.servers.end()) {
            if (t.servers.size() >= MAX_SERVERS_PER_TARGET) shed_one(target, t);
            sit = t.servers.emplace(server, Server{}).first;
        }
        Server& s = sit->second;
        // Charged to the lighter of its writers, so a flooder posting in a real server
        // never drags it into his own share's shedding.
        if (!ledger_.contains(k) || ledger_.held(share) < ledger_.held(s.share)) s.share = share;
        s.used = ++tick_;
        if (!s.holding) {
            s.holding = true;
            s.held = std::move(post);
            s.held_at = now;
            t.holding++;
        } else if (post.mention || !s.held.mention) {
            s.held = std::move(post);
        }
        s.writers.add(share, t.turns);
        s.unread.add(stamp);
        s.fetched_by = {};
        ledger_.put(k, s.share, weight(target, server, s));
        waiting_.insert(target);
        while (ledger_.total() > MAX_BYTES) {
            auto victim = ledger_.victim_except(k);
            if (!victim) break;
            erase_key(*victim);
        }
    }

    // The pushes `target` is owed at `now`: at most one, outside every gap.
    template <typename Judge>
    std::vector<Push> due(const std::string& target, Clock::time_point now, Judge&& judge) {
        std::vector<Push> out;
        auto it = targets_.find(target);
        if (it == targets_.end()) return out;
        flush(it, now, judge, out);
        if (it->second.holding == 0) waiting_.erase(target);
        return out;
    }

    // Every device's owed pushes at `now` (the 1 s timer).
    template <typename Judge>
    std::vector<Push> due_all(Clock::time_point now, Judge&& judge) {
        std::vector<Push> out;
        for (auto w = waiting_.begin(); w != waiting_.end();) {
            auto it = targets_.find(*w);
            if (it != targets_.end()) flush(it, now, judge, out);
            w = (it == targets_.end() || it->second.holding == 0) ? waiting_.erase(w) : std::next(w);
        }
        return out;
    }

    // A post in `server` met a socket of `target` that may never read it (a push fetch on
    // its way out): a push held there stays held, whatever a fetch proves.
    void missed(const std::string& target, const std::string& server) {
        auto it = targets_.find(target);
        if (it == targets_.end()) return;
        auto sit = it->second.servers.find(server);
        if (sit == it->second.servers.end() || !sit->second.holding) return;
        sit->second.unread.add(0);
        sit->second.fetched_by = {};
    }

    // A push fetch of `target` was sent the copies `read` (sorted): a push held for nothing
    // else waits until `until` for the fetch to end.
    void fetching(const std::string& target, const std::vector<uint64_t>& read, Clock::time_point until) {
        auto it = targets_.find(target);
        if (it == targets_.end()) return;
        for (auto& [server, s] : it->second.servers) {
            if (s.holding && s.unread.within(read)) s.fetched_by = until;
        }
    }

    // That fetch is over. `proved` = the phone read it all: a push held for nothing else
    // ends. The server keeps its pace, since a fetch is not the app opening.
    void fetched(const std::string& target, const std::vector<uint64_t>& read, bool proved) {
        auto it = targets_.find(target);
        if (it == targets_.end()) return;
        Target& t = it->second;
        for (auto& [server, s] : t.servers) {
            if (!s.holding) continue;
            s.fetched_by = {};
            if (proved && s.unread.take(read)) {
                release(s);
                t.holding--;
            }
            ledger_.reweigh(key(target, server), weight(target, server, s));
        }
        if (t.holding == 0) {
            t.turns.clear();
            waiting_.erase(target);
        }
    }

    // Every held push, gaps aside: a relay stopping hands them all out, since no snapshot
    // keeps them. The table is not used after it.
    template <typename Judge>
    std::vector<Push> stop(Judge&& judge) {
        std::vector<Push> out;
        for (const auto& target : waiting_) {
            for (auto& [server, s] : targets_.at(target).servers) {
                if (!s.holding || judge(target, server, s.held) != Verdict::Send) continue;
                out.push_back({target, server, std::move(s.held), s.share});
            }
        }
        return out;
    }

    // The device was online long enough to have read everything: what it held goes, its
    // servers keep their pace.
    void drop_held(const std::string& target) {
        auto it = targets_.find(target);
        if (it == targets_.end()) return;
        drop_holds(it->second, target);
        waiting_.erase(target);
    }

    // A server holding nothing whose last push is IDLE old carries nothing worth keeping
    // (5-min sweep).
    void sweep(Clock::time_point now) {
        for (auto it = targets_.begin(); it != targets_.end();) {
            auto& servers = it->second.servers;
            for (auto sit = servers.begin(); sit != servers.end();) {
                const Server& s = sit->second;
                if (s.holding || (s.pushed && now - s.last < IDLE)) {
                    ++sit;
                    continue;
                }
                ledger_.remove(key(it->first, sit->first));
                sit = servers.erase(sit);
            }
            it = servers.empty() ? targets_.erase(it) : std::next(it);
        }
    }

    // The full app joined `server`'s room: it is in sync there, so that server starts over.
    void reset(const std::string& target, const std::string& server) {
        auto it = targets_.find(target);
        if (it == targets_.end()) return;
        auto sit = it->second.servers.find(server);
        if (sit == it->second.servers.end()) return;
        erase_server(it, sit);
    }

    // The device's registrations went: everything about it goes.
    void forget(const std::string& target) {
        auto it = targets_.find(target);
        if (it == targets_.end()) return;
        for (const auto& [server, s] : it->second.servers) ledger_.remove(key(target, server));
        targets_.erase(it);
        waiting_.erase(target);
    }

    // Every server `listed` names, on every device (the operator's denylist).
    template <typename Listed>
    void forget_servers(Listed&& listed) {
        for (auto it = targets_.begin(); it != targets_.end();) {
            auto& servers = it->second.servers;
            for (auto sit = servers.begin(); sit != servers.end();) {
                if (!listed(sit->first)) {
                    ++sit;
                    continue;
                }
                ledger_.remove(key(it->first, sit->first));
                if (sit->second.holding) it->second.holding--;
                sit = servers.erase(sit);
            }
            if (it->second.holding == 0) waiting_.erase(it->first);
            it = servers.empty() ? targets_.erase(it) : std::next(it);
        }
    }

    bool known(const std::string& target, const std::string& server) const {
        auto it = targets_.find(target);
        return it != targets_.end() && it->second.servers.count(server) != 0;
    }
    bool holding(const std::string& target, const std::string& server) const {
        auto it = targets_.find(target);
        if (it == targets_.end()) return false;
        auto sit = it->second.servers.find(server);
        return sit != it->second.servers.end() && sit->second.holding;
    }
    size_t servers(const std::string& target) const {
        auto it = targets_.find(target);
        return it == targets_.end() ? 0 : it->second.servers.size();
    }
    size_t targets() const { return targets_.size(); }
    size_t bytes() const { return ledger_.total(); }

private:
    using TargetTurns = Turns<Clock::time_point>;

    // The shares that wrote behind one held push. It waits on the turn of the one served
    // longest ago, so a stranger posting in a real server cannot make its push wait on the
    // turns he keeps taking with servers of his own.
    class Writers {
    public:
        size_t size() const { return shares_.size(); }
        bool beside(uint64_t share) const {
            return std::any_of(shares_.begin(), shares_.end(), [&](uint64_t s) { return s != share; });
        }
        void clear() { std::vector<uint64_t>().swap(shares_); }
        void add(uint64_t share, const TargetTurns& turns) {
            if (std::find(shares_.begin(), shares_.end(), share) != shares_.end()) return;
            if (shares_.size() < TargetTurns::MAX_SHARES) {
                shares_.push_back(share);
                return;
            }
            auto served = [&](uint64_t s) { return turns.since(s, Clock::time_point::min()); };
            auto latest = std::max_element(shares_.begin(), shares_.end(),
                                           [&](uint64_t a, uint64_t b) { return served(a) < served(b); });
            if (served(share) < served(*latest)) *latest = share;
        }
        Clock::time_point turn(const TargetTurns& turns, Clock::time_point ready) const {
            auto best = Clock::time_point::max();
            for (uint64_t share : shares_) {
                best = std::min(best, turns.since(share, ready));
                if (best == ready) break;
            }
            return best;
        }
        void serve(TargetTurns& turns, Clock::time_point now) const {
            for (uint64_t share : shares_) turns.serve(share, now);
        }

    private:
        std::vector<uint64_t> shares_;
    };

    struct Server {
        bool pushed = false;
        Clock::time_point last{};
        uint32_t count = 0;  // pushes that were no mention, since the app last joined
        bool holding = false;
        Post held;
        Clock::time_point held_at{};
        Writers writers;     // of the push it holds
        Unread unread;       // the copies behind it
        Clock::time_point fetched_by{};  // until then a fetch may be reading them
        uint64_t share = 0;  // what it is charged to
        uint64_t used = 0;   // when it was last written, in ask order
    };
    struct Target {
        bool pushed = false;
        Clock::time_point last{};
        size_t holding = 0;
        TargetTurns turns;
        std::unordered_map<std::string, Server> servers;
    };
    using Map = std::unordered_map<std::string, Target>;

    static std::string key(const std::string& target, const std::string& server) {
        std::string k;
        k.reserve(target.size() + 1 + server.size());
        k.append(target).push_back('\0');
        k.append(server);
        return k;
    }

    // The ids once per table that names them.
    static size_t weight(const std::string& target, const std::string& server, const Server& s) {
        size_t w = 3 * target.size() + 2 * server.size() + ENTRY_OVERHEAD;
        if (s.holding) w += s.held.channel.size() + s.held.sender.size() + s.writers.size() * sizeof(uint64_t) + s.unread.weight();
        return w;
    }

    // When its own server's gap lets a held push go.
    static Clock::time_point ready_at(const Server& s) {
        if (!s.pushed) return s.held_at;
        const auto gap = s.held.mention ? Clock::duration(MENTION_GAP)
                         : s.count >= FIRST_PUSHES ? Clock::duration(LATER_GAP) : Clock::duration(FIRST_GAP);
        return std::max(s.held_at, s.last + gap);
    }

    template <typename Judge>
    void flush(typename Map::iterator it, Clock::time_point now, Judge& judge, std::vector<Push>& out) {
        Target& t = it->second;
        while (t.holding > 0) {
            if (t.pushed && now - t.last < ANY_GAP) return;
            auto best = t.servers.end();
            Clock::time_point best_turn{};
            for (auto sit = t.servers.begin(); sit != t.servers.end(); ++sit) {
                const Server& s = sit->second;
                if (!s.holding || s.fetched_by > now) continue;
                const auto ready = ready_at(s);
                if (ready > now) continue;
                auto turn = s.writers.turn(t.turns, ready);
                if (s.held.mention) turn -= MENTION_HEAD;
                if (best == t.servers.end() || turn < best_turn ||
                    (turn == best_turn && s.held_at < best->second.held_at)) {
                    best = sit;
                    best_turn = turn;
                }
            }
            if (best == t.servers.end()) return;
            Server& s = best->second;
            const Verdict v = judge(it->first, best->first, s.held);
            if (v == Verdict::Hold) return;
            if (v == Verdict::Drop) {
                drop_holds(t, it->first);
                return;
            }
            Post post = std::move(s.held);
            const Writers writers = std::move(s.writers);
            release(s);
            t.holding--;
            ledger_.reweigh(key(it->first, best->first), weight(it->first, best->first, s));
            if (v == Verdict::Skip) continue;
            s.pushed = true;
            s.last = now;
            if (!post.mention) s.count++;
            t.pushed = true;
            t.last = now;
            writers.serve(t.turns, now);
            out.push_back({it->first, best->first, std::move(post), s.share});
            settle_turns(t);
        }
    }

    static void release(Server& s) {
        s.holding = false;
        s.held = Post{};
        s.writers.clear();
        s.unread.clear();
        s.fetched_by = {};
    }

    static void settle_turns(Target& t) {
        if (t.holding == 0) return t.turns.clear();
        auto oldest = Clock::time_point::max();
        for (const auto& [server, s] : t.servers) {
            if (s.holding) oldest = std::min(oldest, s.held_at);
        }
        t.turns.forget_until(oldest);
    }

    void drop_holds(Target& t, const std::string& target) {
        for (auto& [server, s] : t.servers) {
            if (!s.holding) continue;
            release(s);
            ledger_.reweigh(key(target, server), weight(target, server, s));
        }
        t.holding = 0;
        t.turns.clear();
    }

    // A full set gives up the least recently written server of the share holding the
    // most of it (a tie goes to the higher share id, which the hourly key makes arbitrary),
    // one whose held push others wrote behind too only when the share has no other: a
    // member charged with a real server's push would shed it with a crowd of his own rooms.
    void shed_one(const std::string& target, Target& t) {
        // Every post to a full set from a server it does not hold comes here: no key is
        // built and no ledger asked inside these loops.
        std::unordered_map<uint64_t, size_t> held;
        for (const auto& [server, s] : t.servers) held[s.share]++;
        uint64_t heaviest = 0;
        size_t most = 0;
        for (const auto& [share, n] : held) {
            if (n > most || (n == most && share > heaviest)) {
                most = n;
                heaviest = share;
            }
        }
        auto victim = t.servers.end();
        bool victim_shared = false;
        for (auto sit = t.servers.begin(); sit != t.servers.end(); ++sit) {
            const Server& s = sit->second;
            if (s.share != heaviest) continue;
            const bool shared = s.holding && s.writers.beside(heaviest);
            if (victim == t.servers.end() || (shared != victim_shared ? victim_shared : s.used < victim->second.used)) {
                victim = sit;
                victim_shared = shared;
            }
        }
        if (victim == t.servers.end()) return;
        ledger_.remove(key(target, victim->first));
        if (victim->second.holding) t.holding--;
        t.servers.erase(victim);
    }

    void erase_server(typename Map::iterator it,
                      typename std::unordered_map<std::string, Server>::iterator sit) {
        ledger_.remove(key(it->first, sit->first));
        if (sit->second.holding) it->second.holding--;
        it->second.servers.erase(sit);
        if (it->second.holding == 0) waiting_.erase(it->first);
        if (it->second.servers.empty()) targets_.erase(it);
    }

    void erase_key(const std::string& k) {
        const size_t at = k.find('\0');
        auto it = targets_.find(k.substr(0, at));
        if (it == targets_.end()) {
            ledger_.remove(k);
            return;
        }
        auto sit = it->second.servers.find(k.substr(at + 1));
        if (sit == it->second.servers.end()) {
            ledger_.remove(k);
            return;
        }
        erase_server(it, sit);
    }

    Map targets_;
    uint64_t tick_ = 0;
    // Devices holding a push, the only ones the timer walks.
    std::unordered_set<std::string> waiting_;
    FairShare<std::string> ledger_;
};

}  // namespace chan_pace
