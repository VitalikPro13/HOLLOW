// Random lives of phones whose push fetches and app come, go and die while messages come in
// (RELAY_LIVE_ONLY=fetch_fuzz, seed RELAY_LIVE_SEED): whatever the order, a message no fetch
// proved it read is followed by a push naming its conversation, and stays fetchable unless
// some join took it. Included by test_relay_live.cpp.

#include <random>

namespace fetch_fuzz {

static constexpr int CONVERSATIONS = 3;  // two people's DMs and one server
static constexpr int SERVER = 2;

struct Push {
    std::chrono::steady_clock::time_point at;
    json body;
};

// Answers the pushes that came, each as soon as its body is in.
static void collect(int lfd, std::vector<Push>& out, int ms) {
    auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
    for (;;) {
        pollfd p{lfd, POLLIN, 0};
        if (poll(&p, 1, left_ms(deadline)) <= 0) return;
        const int c = accept(lfd, nullptr, nullptr);
        if (c < 0) return;
        std::string req;
        size_t body = std::string::npos;
        char buf[4096];
        for (;;) {
            const size_t head = req.find("\r\n\r\n"), len = req.find("ontent-Length: ");
            if (head != std::string::npos && len < head) {
                body = head + 4;
                if (req.size() >= body + std::stoul(req.substr(len + 15))) break;
            }
            pollfd q{c, POLLIN, 0};
            const ssize_t n = poll(&q, 1, 1000) > 0 ? read(c, buf, sizeof(buf)) : 0;
            if (n <= 0) break;
            req.append(buf, static_cast<size_t>(n));
        }
        const std::string ok = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        (void)!write(c, ok.data(), ok.size());
        close(c);
        json j = body == std::string::npos ? json() : json::parse(req.substr(body), nullptr, false);
        if (j.is_object()) out.push_back({std::chrono::steady_clock::now(), std::move(j)});
    }
}

struct Message {
    int conversation;
    std::string text;
    std::chrono::steady_clock::time_point at;
    bool to_app;         // the app was up and no fetch stood in its place: no push is owed
    bool read = false;   // a fetch that closed in order had read it
    bool taken = false;  // some join may have taken its copy
};

struct Fetch {
    int id;
    std::unique_ptr<Peer> socket;
};

// Who holds a conversation's slot as far as the test can tell, the app wherever it may.
static constexpr int NOBODY = -1, APP = -2;

struct Phone {
    Ident id;
    std::string token;
    std::string rooms[CONVERSATIONS];
    int slot[CONVERSATIONS] = {NOBODY, NOBODY, NOBODY};
    std::vector<Message> messages;
    std::vector<Fetch> fetches;
    int next_fetch = 0;
    std::unique_ptr<Peer> app;
    std::chrono::steady_clock::time_point app_at;
    std::string sid;
    std::set<int> session_rooms;
    std::string log;

    void note(const std::string& what) { log += " [" + what + "]"; }
    void joined(int c, int who) {
        if (slot[c] != APP) slot[c] = who;
        for (auto& m : messages) m.taken = m.taken || m.conversation == c;
    }
    void left(int who) {
        for (int& s : slot) s = s == who ? NOBODY : s;
    }
};

static std::set<std::string> texts_in(Peer& p) {
    std::set<std::string> out;
    for (const auto& f : p.ws.inbox) {
        if (!f.text && !f.data.empty() && f.data[0] == 0x06) out.insert(f.data.substr(f.data.rfind('\0') + 1));
    }
    return out;
}

static void end_fetch(Phone& p, size_t i, bool in_order, bool reads) {
    Fetch f = std::move(p.fetches[i]);
    p.fetches.erase(p.fetches.begin() + static_cast<std::ptrdiff_t>(i));
    p.left(f.id);
    p.note((in_order ? "closes " : "dies ") + std::to_string(f.id));
    if (!in_order) return f.socket->ws.abort();
    if (reads) sync(*f.socket);
    // What a client pumps while it closes it answers too.
    f.socket->ws.close_clean();
    const auto seen = texts_in(*f.socket);
    for (auto& m : p.messages) m.read = m.read || seen.count(m.text);
}

static void end_app(Phone& p) {
    p.left(APP);
    p.app->ws.abort();
    p.app.reset();
    p.note("app dies");
}

static void start_app(Phone& p, std::mt19937& r) {
    const bool again = !p.sid.empty() && r() % 2;
    p.app = login3(p.id, again ? p.sid : "new", 0);
    p.app_at = std::chrono::steady_clock::now();
    const bool back = resumed(*p.app);
    if (!p.app->sid.empty()) p.sid = p.app->sid;
    p.note(back ? "app resumes" : "app logs in");
    if (!back) p.session_rooms.clear();
    for (int c : p.session_rooms) p.slot[c] = APP;
    for (int c = 0; c < SERVER; c++) {
        if (r() % 2) continue;
        join(*p.app, p.rooms[c]);
        p.joined(c, APP);
        p.slot[c] = APP;
        p.session_rooms.insert(c);
        p.note("app joins " + std::to_string(c));
    }
}

static void write_to(Phone& p, Peer& from, int c, bool as_json) {
    Message m{c, p.token + "#" + std::to_string(p.messages.size()), {}, p.app && p.slot[c] < 0};
    p.note("message " + std::to_string(p.messages.size()) + " in " + std::to_string(c));
    m.at = std::chrono::steady_clock::now();
    if (c == SERVER) {
        // A mention: its gap is ten seconds, a post's two minutes.
        from.send_bin(pace_mention(p.rooms[c], p.id.peer, m.text));
    } else if (as_json) {
        from.send({{"type", "direct"}, {"room", p.rooms[c]}, {"target", p.id.peer}, {"data", m.text}});
    } else {
        from.send_bin(frame(0x04, {p.rooms[c], p.id.peer}, m.text));
    }
    sync(from);
    p.messages.push_back(std::move(m));
}

static void step(Phone& p, std::unique_ptr<Peer> (&from)[CONVERSATIONS], std::mt19937& r) {
    const auto op = r() % 20;
    const int c = static_cast<int>(r() % CONVERSATIONS);
    const size_t i = p.fetches.empty() ? 0 : r() % p.fetches.size();
    if (op < 8) {
        write_to(p, *from[c], c, r() % 5 == 0);
    } else if (op < 12 && p.fetches.size() < 3) {
        p.fetches.push_back({p.next_fetch++, login(p.id, "fetch")});
        Fetch& f = p.fetches.back();
        f.socket->send({{"type", "join"}, {"room", p.rooms[c]}});
        sync(*f.socket);
        p.joined(c, f.id);
        p.note("fetch " + std::to_string(f.id) + " joins " + std::to_string(c));
    } else if (op == 12 && !p.fetches.empty()) {
        sync(*p.fetches[i].socket);
        p.note(std::to_string(p.fetches[i].id) + " reads");
    } else if (op == 13 && !p.fetches.empty()) {
        Fetch& f = p.fetches[i];
        const bool joins = r() % 2;
        f.socket->send({{"type", joins ? "join" : "leave"}, {"room", p.rooms[c]}});
        sync(*f.socket);
        if (joins) p.joined(c, f.id);
        if (!joins && p.slot[c] == f.id) p.slot[c] = NOBODY;
        p.note(std::to_string(f.id) + (joins ? " joins " : " leaves ") + std::to_string(c));
    } else if (op > 13 && op < 17 && !p.fetches.empty()) {
        end_fetch(p, i, r() % 3 != 0, r() % 4 != 0);
    } else if (op == 17 && !p.app) {
        start_app(p, r);
    } else if (op > 17 && p.app) {
        end_app(p);
    }
    // Never up long enough to count as having read everything (a test build's four seconds).
    if (p.app && std::chrono::steady_clock::now() - p.app_at > std::chrono::seconds(2)) end_app(p);
}

static void run() {
    const char* given = getenv("RELAY_LIVE_SEED");
    const unsigned seed = given ? static_cast<unsigned>(atoi(given)) : 20261217;
    printf("push: whatever a phone's fetches and app do, no unread message stays silent (seed %u)\n", seed);
    const int lfd = hold_push_port();
    if (lfd < 0) return;
    std::mt19937 r(seed);
    std::unique_ptr<Peer> from[CONVERSATIONS];
    for (auto& f : from) f = login(Ident());
    std::vector<Phone> phones(24);
    for (size_t i = 0; i < phones.size(); i++) {
        Phone& p = phones[i];
        p.token = "fz-" + std::to_string(i) + "-" + g_tag;
        for (int c = 0; c < CONVERSATIONS; c++) {
            p.rooms[c] = c == SERVER ? random_hex(16) : room_name(p.token + std::to_string(c));
            join(*from[c], p.rooms[c]);
        }
        auto a = login(p.id);
        a->send({{"type", "register_push_token"}, {"token", p.token}, {"platform", "android"}});
        sync(*a);
        a->ws.close_clean();
    }
    std::vector<Push> pushes;
    for (int n = 0; n < 30; n++) {
        for (auto& p : phones) {
            collect(lfd, pushes, 0);
            step(p, from, r);
        }
    }
    for (auto& p : phones) {
        for (auto& f : p.fetches) f.socket->ws.abort();
        if (p.app) end_app(p);
        p.note("all dead");
    }
    // A DM's and a mention's gap, then the five seconds between two pushes.
    collect(lfd, pushes, 18000);
    size_t total = 0, unread = 0, silent = 0, lost = 0;
    for (auto& p : phones) {
        auto last = login(p.id, "fetch");
        for (const auto& room : p.rooms) last->send({{"type", "join"}, {"room", room}});
        sync(*last);
        const auto left = texts_in(*last);
        for (const auto& m : p.messages) {
            total++;
            if (m.read || m.to_app) continue;
            unread++;
            const bool woken = std::any_of(pushes.begin(), pushes.end(), [&](const Push& w) {
                if (w.at < m.at || w.body.value("token", "") != p.token) return false;
                const std::string server = w.body.value("server", "");
                return m.conversation == SERVER ? server == p.rooms[SERVER]
                                                : server.empty() && w.body.value("sender", "") == from[m.conversation]->id.peer;
            });
            const bool here = m.taken || left.count(m.text);
            silent += !woken;
            lost += !here;
            if (!woken || !here) printf("  %s %s:%s\n", woken ? "gone" : "silent", m.text.c_str(), p.log.c_str());
        }
        last->ws.close_clean();
        pace_unregister(p.id);
    }
    printf("  %zu messages, %zu unread, %zu pushes\n", total, unread, pushes.size());
    check("(the run had messages to lose)", unread > total / 4);
    check("every unread message is followed by a push for its conversation", silent == 0);
    check("and stays fetchable until a join takes it", lost == 0);
    close(lfd);
}

}  // namespace fetch_fuzz
