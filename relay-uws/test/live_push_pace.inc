// What ends a waiting wake or a held channel push before its turn, and what does not
// (wake_pace.h, chan_pace.h, ws_handler.cpp judge_held and go_offline). Included by
// test_relay_live.cpp; a test build counts a device as settled after four seconds online.

// A phone with a push token whose socket is gone.
static void pace_phone_away(const Ident& id, const std::string& token) {
    auto p = login(id);
    p->send({{"type", "register_push_token"}, {"token", token}, {"platform", "android"}});
    check("(the phone registers a token)", next(*p, typed("push_token_registered")).has_value());
    p->ws.abort();
}

static void pace_unregister(const Ident& id) {
    auto back = login(id);
    back->send({{"type", "unregister_push_token"}});
    sync(*back);
}

static std::string pace_mention(const std::string& room, const std::string& target, const std::string& payload) {
    return frame(0x09, {room, target, "c"}, std::string(1, '\x01') + payload);
}

static void pace_login_that_dies(int lfd) {
    printf("push: a login that dies before it read anything ends no wait\n");
    const std::string room = room_name("pace-dies");
    auto b = login(Ident());
    auto c = login(Ident());
    join(*b, room);
    const std::string other = room_name("pace-dies-2");
    join(*c, other);
    settle({b.get(), c.get()});
    {
        Ident phone;
        const std::string token = "pace-dies-" + g_tag;
        pace_phone_away(phone, token);
        b->send_bin(frame(0x04, {room, phone.peer}, "pd-1"));
        check("(the first DM wakes the phone)", push_bodies(lfd, token, 1500).size() == 1);
        b->send_bin(frame(0x04, {room, phone.peer}, "pd-2"));
        c->send_bin(frame(0x04, {other, phone.peer}, "pd-3"));
        settle({b.get(), c.get()});
        {
            // It joins one room and reads it (an app before sessions: read is read).
            auto app = login(phone);
            join(*app, other);
            check("(it reads one conversation)", next(*app, bin(frame(0x06, {other, c->id.peer}, "pd-3"))).has_value());
            app->ws.abort();
        }
        auto w = push_bodies(lfd, token, 3000);
        check("the conversation it never read wakes it, the one it read does not",
              w.size() == 1 && w[0].value("sender", "") == b->id.peer);
        pace_unregister(phone);
    }
    {
        // A session's frames count as read once acked, not when written to a dying socket.
        Ident phone;
        const std::string token = "pace-ring-" + g_tag;
        pace_phone_away(phone, token);
        b->send_bin(frame(0x04, {room, phone.peer}, "pr-1"));
        check("(the first DM wakes the phone)", push_bodies(lfd, token, 1500).size() == 1);
        b->send_bin(frame(0x04, {room, phone.peer}, "pr-2"));
        settle({b.get()});
        {
            auto app = login3(phone, "new", 0);
            join(*app, room);
            check("(the DM is written to its socket)", next(*app, bin(frame(0x06, {room, b->id.peer}, "pr-2"))).has_value());
            app->ws.abort();
        }
        check("a DM the app never acked wakes it again", push_bodies(lfd, token, 3000).size() == 1);
        pace_unregister(phone);
    }
    {
        Ident phone;
        const std::string token = "pace-stays-" + g_tag, server = random_hex(16);
        pace_phone_away(phone, token);
        join(*b, server);
        b->send_bin(frame(0x04, {room, phone.peer}, "ps-1"));
        b->send_bin(pace_mention(server, phone.peer, "ps-m1"));
        check("(a DM and a mention wake the phone)", push_bodies(lfd, token, 1500).size() == 2);
        b->send_bin(frame(0x04, {room, phone.peer}, "ps-2"));
        b->send_bin(pace_mention(server, phone.peer, "ps-m2"));
        settle({b.get()});
        const json waits = deny_report(phone.peer);
        check("(both wait again)", waits.value("dm_waits", 0) == 1 && waits.value("push_servers", 0) == 1);
        {
            auto app = login(phone);
            check("nothing goes while the app is online", push_bodies(lfd, token, 5000).empty());
            app->ws.abort();
        }
        check("an app up long enough to read it all ends what waited", push_bodies(lfd, token, 7000).empty());
        pace_unregister(phone);
    }
    {
        Ident phone;
        const std::string token = "pace-chan-" + g_tag, first = random_hex(16), held = random_hex(16), joined = random_hex(16);
        pace_phone_away(phone, token);
        for (const auto& srv : {first, held, joined}) join(*b, srv);
        settle({b.get()});
        b->send_bin(channel_frame(first, phone.peer, "c", "pc-1"));
        const auto t0 = std::chrono::steady_clock::now();
        check("(a post wakes the phone)", push_bodies(lfd, token, 1500).size() == 1);
        b->send_bin(channel_frame(held, phone.peer, "c", "pc-2"));
        b->send_bin(channel_frame(joined, phone.peer, "c", "pc-3"));
        settle({b.get()});
        auto until = [&](int ms) {
            return static_cast<int>(std::max<int64_t>(0, std::chrono::duration_cast<std::chrono::milliseconds>(
                                                            t0 + std::chrono::milliseconds(ms) - std::chrono::steady_clock::now()).count()));
        };
        // Online over the end of the five-second gap, and gone before it counts as settled.
        sleep_ms(until(4000));
        {
            auto app = login(phone);
            join(*app, joined);
            check("the gap ending while the app is online pushes nothing", push_bodies(lfd, token, until(6800)).empty());
            app->ws.abort();
        }
        auto w = push_bodies(lfd, token, 8000);
        check("the held push of a server it never joined goes after it died, the joined one's does not",
              w.size() == 1 && w[0].value("server", "") == held);
        pace_unregister(phone);
    }
}

// A message that reaches an app between its login and its join of that room is kept for
// the join; the wake is asked and held, so an app that dies before the join replays it
// still wakes the phone, and one that read it does not.
static void pace_before_the_join(int lfd) {
    printf("push: a message that came before the dying app joined wakes the phone\n");
    const std::string room = room_name("pace-early"), server = random_hex(16);
    auto b = login(Ident());
    join(*b, room);
    join(*b, server);
    settle({b.get()});
    enum Kind { Dm, Json, Post };
    for (Kind kind : {Dm, Json, Post}) {
        Ident phone;
        const std::string token = std::string("pace-early-") + (kind == Dm ? "dm" : kind == Json ? "json" : "post") + "-" + g_tag;
        pace_phone_away(phone, token);
        auto app = login(phone);
        const std::string text = token + "-msg";
        if (kind == Dm) b->send_bin(frame(0x04, {room, phone.peer}, text));
        if (kind == Json) b->send({{"type", "direct"}, {"room", room}, {"target", phone.peer}, {"data", text}});
        if (kind == Post) b->send_bin(channel_frame(server, phone.peer, "c", text));
        settle({b.get()});
        check("(nothing wakes the phone while its app is up)", push_bodies(lfd, token, 1000).empty());
        app->ws.abort();
        auto w = push_bodies(lfd, token, 3000);
        const char* label = kind == Dm   ? "a DM that came before the dying app joined wakes the phone"
                            : kind == Json ? "so does its JSON form"
                                           : "and a post in a server it never joined";
        check(label, w.size() == 1 && w[0].value("sender", "") == b->id.peer);
        pace_unregister(phone);
    }
    {
        Ident phone;
        const std::string token = "pace-early-read-" + g_tag;
        pace_phone_away(phone, token);
        auto app = login(phone);
        b->send_bin(frame(0x04, {room, phone.peer}, "per-1"));
        settle({b.get()});
        join(*app, room);
        check("(the join replays it)", next(*app, bin(frame(0x06, {room, b->id.peer}, "per-1"))).has_value());
        app->ws.abort();
        check("one the app read before it died wakes nothing", push_bodies(lfd, token, 3000).empty());
        pace_unregister(phone);
    }
    {
        Ident phone;
        const std::string token = "pace-early-settled-" + g_tag;
        pace_phone_away(phone, token);
        auto app = login(phone);
        b->send_bin(frame(0x04, {room, phone.peer}, "pes-1"));
        settle({b.get()});
        check("an app that stays up past settling is woken for nothing", push_bodies(lfd, token, 5500).empty());
        app->ws.abort();
        check("nor once it is gone", push_bodies(lfd, token, 2500).empty());
        pace_unregister(phone);
    }
}

// A quiet direct (0x0B, x2-wakes): a live-only frame whose late copy its receiver drops
// unread. Delivered as 0x04 is to a device that is up, never kept for one that is away,
// never a wake, and never handed off when a session in grace ends.
// A quiet direct kept for an app that was up but not in its room is no DM a wake waits
// for, wherever it goes next: left in the queue, taken by a push fetch, or replayed into the
// session's ring. The app read every ordinary DM before it died.
static void pace_quiet_keeps_no_wait(int lfd) {
    printf("push: a quiet direct keeps no wait for DMs the app read\n");
    const std::string room = room_name("pace-qw"), other = room_name("pace-qw2");
    auto b = login(Ident());
    join(*b, room);
    join(*b, other);
    settle({b.get()});
    enum Case { Control, Queued, Fetched, Ringed };
    const char* labels[] = {
        "(control) a read conversation wakes nothing",
        "a quiet direct left in the queue keeps no wait",
        "nor one a push fetch took",
        "nor one replayed into the session's ring",
    };
    for (int c = Control; c <= Ringed; c++) {
        Ident phone;
        const std::string token = "pace-qw-" + std::to_string(c) + "-" + g_tag;
        const auto quiet = bin(frame(0x06, {other, b->id.peer}, "qw-q"));
        pace_phone_away(phone, token);
        if (c == Fetched) {
            auto app = login(phone);
            b->send_bin(frame(0x0B, {other, phone.peer}, "qw-q"));
            settle({b.get()});
            app->ws.abort();
        }
        b->send_bin(frame(0x04, {room, phone.peer}, "qw-1"));
        check("(the first DM wakes the phone)", push_bodies(lfd, token, 1500).size() == 1);
        b->send_bin(frame(0x04, {room, phone.peer}, "qw-2"));
        settle({b.get()});
        if (c == Fetched) {
            auto fetch = login(phone, "fetch");
            fetch->send({{"type", "join"}, {"room", other}});
            check("(a push fetch takes the quiet direct)", next(*fetch, quiet).has_value());
            sync(*fetch);
            fetch->ws.close_clean();
            settle({b.get()});
        }
        {
            auto app = c == Ringed ? login3(phone, "new", 0) : login(phone);
            join(*app, room);
            check("(it reads the conversation)", next(*app, bin(frame(0x06, {room, b->id.peer}, "qw-2"))).has_value());
            if (c == Queued || c == Ringed) {
                b->send_bin(frame(0x0B, {other, phone.peer}, "qw-q"));
                settle({b.get()});
            }
            if (c == Ringed) {
                app->send({{"type", "ack"}, {"h", app->ws.counted}});
                sync(*app);
                join(*app, other);
                check("(the quiet direct is replayed into the ring, unacked)", next(*app, quiet).has_value());
            }
            app->ws.abort();
        }
        check(labels[c], push_bodies(lfd, token, 12000).empty());
        pace_unregister(phone);
    }
}

static void pace_quiet_direct(int lfd) {
    printf("push: a quiet direct never parks for an away device and never wakes it\n");
    const std::string room = room_name("pace-quiet");
    auto b = login(Ident());
    join(*b, room);
    settle({b.get()});
    {
        Ident q;
        auto s = login3(q, "new", 0);
        check("a session's login says the relay takes quiet directs", s->answer.value("quiet_direct", false));
        s->ws.abort();
        auto r = login3(q, s->sid, s->ws.counted);
        check("and so does its resume",
              r->answer.value("type", "") == "resumed" && r->answer.value("quiet_direct", false));
    }
    {
        Ident phone;
        const std::string token = "pace-quiet-away-" + g_tag;
        pace_phone_away(phone, token);
        b->send_bin(frame(0x0B, {room, phone.peer}, "pq-1"));
        settle({b.get()});
        check("a quiet direct for an away phone wakes nothing", push_bodies(lfd, token, 2500).empty());
        b->send_bin(frame(0x04, {room, phone.peer}, "pq-2"));
        check("(an ordinary one does)", push_bodies(lfd, token, 2500).size() == 1);
        auto app = login(phone);
        join(*app, room);
        check("(the ordinary one is replayed)", next(*app, bin(frame(0x06, {room, b->id.peer}, "pq-2"))).has_value());
        check("and it was never kept for the join", !next(*app, bin(frame(0x06, {room, b->id.peer}, "pq-1")), 1500));
        app->ws.abort();
        pace_unregister(phone);
    }
    {
        // A room nobody holds: the deposit branch with no membership to check.
        Ident phone;
        const std::string token = "pace-quiet-empty-" + g_tag, empty = room_name("pace-quiet-empty");
        pace_phone_away(phone, token);
        b->send_bin(frame(0x0B, {empty, phone.peer}, "pqx-1"));
        settle({b.get()});
        check("a quiet direct into a room nobody holds wakes nothing", push_bodies(lfd, token, 2500).empty());
        b->send_bin(frame(0x04, {empty, phone.peer}, "pqx-2"));
        check("(an ordinary one does)", push_bodies(lfd, token, 2500).size() == 1);
        auto app = login(phone);
        join(*app, empty);
        check("(the ordinary one is replayed there)", next(*app, bin(frame(0x06, {empty, b->id.peer}, "pqx-2"))).has_value());
        check("and the quiet one was never kept", !next(*app, bin(frame(0x06, {empty, b->id.peer}, "pqx-1")), 1500));
        app->ws.abort();
        pace_unregister(phone);
    }
    {
        Ident phone;
        const std::string token = "pace-quiet-early-" + g_tag;
        pace_phone_away(phone, token);
        {
            auto app = login(phone);
            b->send_bin(frame(0x0B, {room, phone.peer}, "pqe-1"));
            settle({b.get()});
            app->ws.abort();
        }
        check("an app that dies between its login and its join is woken for none", push_bodies(lfd, token, 3000).empty());
        auto app = login(phone);
        join(*app, room);
        check("(kept for an app that was up: its join replays it)",
              next(*app, bin(frame(0x06, {room, b->id.peer}, "pqe-1"))).has_value());
        b->send_bin(frame(0x0B, {room, phone.peer}, "pqe-2"));
        check("a quiet direct reaches an app in the room live", next(*app, bin(frame(0x06, {room, b->id.peer}, "pqe-2"))).has_value());
        app->ws.abort();
        pace_unregister(phone);
    }
    {
        Ident phone;
        const std::string token = "pace-quiet-grace-" + g_tag;
        pace_phone_away(phone, token);
        {
            auto app = login3(phone, "new", 0);
            join(*app, room);
            settle({app.get()});
            app->ws.abort();
        }
        settle({b.get()});
        b->send_bin(frame(0x0B, {room, phone.peer}, "pqg-1"));
        settle({b.get()});
        check("a session in grace is woken for no quiet direct", push_bodies(lfd, token, 2500).empty());
        b->send_bin(frame(0x04, {room, phone.peer}, "pqg-2"));
        check("(an ordinary one wakes it)", push_bodies(lfd, token, 2500).size() == 1);
        if (g_grace_secs == 0) g_grace_secs = login3(Ident(), "new", 0)->answer.value("grace_secs", 0);
        sleep_ms(static_cast<int>(g_grace_secs) * 1000 + 1500);
        auto back = login(phone);
        join(*back, room);
        check("(the grace's end hands the ordinary one to the mailbox)",
              next(*back, bin(frame(0x06, {room, b->id.peer}, "pqg-2"))).has_value());
        check("but no quiet direct", !next(*back, bin(frame(0x06, {room, b->id.peer}, "pqg-1")), 1500));
        back->ws.abort();
        pace_unregister(phone);
    }
    pace_quiet_keeps_no_wait(lfd);
}

// A quiet direct kept for an app that was up is live-only: no snapshot keeps it, so after a
// restart it can never come back as an ordinary DM a wake waits for. The ordinary one beside
// it is kept.
struct QuietRestart {
    Ident phone;
    std::string room, sender;
};
static QuietRestart& qd_restart() {
    static QuietRestart r;
    return r;
}

static void qd_restart_before(Peer& sender) {
    QuietRestart& r = qd_restart();
    r.room = room_name("qd-rs");
    r.sender = sender.id.peer;
    join(sender, r.room);
    settle({&sender});
    auto app = login(r.phone);
    sender.send_bin(frame(0x0B, {r.room, r.phone.peer}, "qd-rs-quiet"));
    sender.send_bin(frame(0x04, {r.room, r.phone.peer}, "qd-rs-plain"));
    settle({&sender});
    app->ws.abort();
}

static void qd_restart_after() {
    printf("push: a quiet direct is never kept across a relay restart\n");
    QuietRestart& r = qd_restart();
    auto app = login(r.phone);
    join(*app, r.room);
    check("(the ordinary direct kept for the app survives the restart)",
          next(*app, bin(frame(0x06, {r.room, r.sender}, "qd-rs-plain"))).has_value());
    check("the quiet one beside it does not", !next(*app, bin(frame(0x06, {r.room, r.sender}, "qd-rs-quiet")), 1500));
    app->ws.abort();
}

static void pace_gone_token(int lfd) {
    printf("push: a token the push service reports gone is pushed no more\n");
    const std::string room = room_name("pace-gone"), server = random_hex(16);
    auto b = login(Ident());
    join(*b, room);
    join(*b, server);
    settle({b.get()});
    {
        Ident phone;
        const std::string token = "pace-gone-" + g_tag;
        pace_phone_away(phone, token);
        b->send_bin(frame(0x04, {room, phone.peer}, "pg-1"));
        check("(the sidecar answers the wake with 500)", push_bodies(lfd, token, 1500, "500 Internal Server Error").size() == 1);
        check("(that keeps the token)", !deny_until(phone.peer, "", "", [](const json& j) { return !j.value("token", false); }, 2500));
        b->send_bin(channel_frame(server, phone.peer, "c", "pg-2"));
        check("(and the next with 410)", push_bodies(lfd, token, 1500, "410 Gone").size() == 1);
        check("a 410 takes the token and every pace of the device",
              deny_until(phone.peer, "", "", [](const json& j) {
                  return !j.value("token", true) && !j.value("woken", true) && j.value("dm_waits", 1) == 0 && j.value("push_servers", 1) == 0;
              }, 3000));
        b->send_bin(frame(0x04, {room, phone.peer}, "pg-3"));
        check("so nothing is pushed to it again", push_bodies(lfd, token, 2000).empty());
        check("while its messages still wait for it", deny_report(phone.peer).value("queued_for", 0) >= 2);
    }
    {
        // The 410 is on its way while the app registers a new token.
        Ident phone;
        const std::string token = "pace-old-" + g_tag, renewed = "pace-new-" + g_tag;
        pace_phone_away(phone, token);
        b->send_bin(frame(0x04, {room, phone.peer}, "pn-1"));
        settle({b.get()});
        pace_phone_away(phone, renewed);
        check("(the old token's wake is answered with 410)", push_bodies(lfd, token, 1500, "410 Gone").size() == 1);
        check("a token registered since is not the one that failed",
              !deny_until(phone.peer, "", "", [](const json& j) { return !j.value("token", false); }, 2500));
        pace_unregister(phone);
    }
}

static void pace_unregistered(int lfd) {
    printf("push: unregistering the token forgets what waits on it\n");
    const std::string room = room_name("pace-unreg"), server = random_hex(16);
    auto b = login(Ident());
    join(*b, room);
    join(*b, server);
    Ident phone;
    const std::string token = "pace-unreg-" + g_tag;
    pace_phone_away(phone, token);
    settle({b.get()});
    for (const char* text : {"pu-1", "pu-2"}) {
        b->send_bin(frame(0x04, {room, phone.peer}, text));
        b->send_bin(channel_frame(server, phone.peer, "c", text));
    }
    settle({b.get()});
    const json held = deny_report(phone.peer);
    check("(a wake waits and a server is paced)", held.value("dm_waits", 0) == 1 && held.value("push_servers", 0) == 1);
    auto app = login(phone);
    app->send({{"type", "unregister_push_token"}});
    sync(*app);
    const json after = deny_report(phone.peer);
    check("both tables forget the device", after.value("dm_waits", 1) == 0 && after.value("push_servers", 1) == 0 &&
                                               !after.value("woken", true) && !after.value("token", true));
    push_bodies(lfd, token, 300);
}

// A second message inside the first one's gap, and then a push fetch of that room: whether
// the waiting wake still goes when the gap ends. Every case runs side by side, each with a
// phone of its own, since each sits out the same ten seconds.
static void pace_fetch_reads(int lfd) {
    printf("push: a wake ends when the phone proved it read what it waits for, and only then\n");
    enum How { None, Reads, ReadsPlain, Dies, ClosesUnread, OtherRoom, MissesLive, LaterPost, StaysOpen, NoCopy };
    struct Case {
        const char* name;
        const char* label;
        bool channel, grace;
        How how;
        size_t wakes;  // at the gap's end
        Ident phone = {};
        std::string room = {}, token = {};
        std::unique_ptr<Peer> fetch = {};
        std::unique_ptr<Peer> app = {};
    };
    std::vector<Case> cases;
    auto add = [&](const char* name, bool channel, bool grace, How how, size_t wakes, const char* label) {
        Case c{name, label, channel, grace, how, wakes};
        c.room = channel ? random_hex(16) : room_name(std::string("pf-") + name);
        c.token = std::string("pf-") + name + "-" + g_tag;
        cases.push_back(std::move(c));
    };
    // First, so its fetch comes well inside a test build's five seconds of grace.
    add("dmgrace", false, true, Reads, 0, "a DM the first wake's fetch read from the ring of a session in grace wakes nothing more");
    add("dm", false, false, Reads, 0, "nor one it read from the offline queue");
    add("dmplain", false, false, ReadsPlain, 0, "nor with the app's own close frame, which names no reason");
    add("ch", true, false, Reads, 0, "a post the first push's fetch read pushes nothing more");
    add("dmnone", false, false, None, 1, "(without a fetch the DM's wake goes)");
    add("dmdies", false, false, Dies, 1, "a fetch that was killed ends no DM's wake");
    add("chdies", true, false, Dies, 1, "nor a held push");
    add("dmunread", false, false, ClosesUnread, 1, "one that closed before it read what was written ends no DM's wake");
    add("chunread", true, false, ClosesUnread, 1, "nor a held push");
    add("chother", true, false, OtherRoom, 1, "a fetch of another room ends nothing");
    add("dmlive", false, false, MissesLive, 1, "a DM written to the fetch on its way out keeps the wake");
    add("chlive", true, false, MissesLive, 1, "so does a post that met it");
    add("chlater", true, false, LaterPost, 1, "a post deposited after the fetch is pushed as usual");
    add("chnocopy", true, false, NoCopy, 1, "a post with no copy here to read keeps its push");
    add("dmopen", false, false, StaysOpen, 0, "a DM's gap ending while the fetch still reads wakes nothing");
    add("chopen", true, false, StaysOpen, 0, "nor does a post's");
    auto b = login(Ident());
    auto post = [&](const Case& c, const std::string& text) {
        b->send_bin(c.channel ? pace_mention(c.room, c.phone.peer, c.token + text) : frame(0x04, {c.room, c.phone.peer}, c.token + text));
    };
    auto deposit = [&](const Case& c, const std::string& text) { return bin(frame(0x06, {c.room, b->id.peer}, c.token + text)); };
    for (auto& c : cases) join(*b, c.room);
    for (auto& c : cases) {
        c.app = login3(c.phone, "new", 0);
        c.app->send({{"type", "register_push_token"}, {"token", c.token}, {"platform", "android"}});
        sync(*c.app);
        if (!c.grace) c.app->send({{"type", "end"}});
    }
    for (auto& c : cases) {
        if (!c.grace) c.app->ws.close_clean();
    }
    for (auto& c : cases) {
        if (c.grace) join(*c.app, c.room);
        if (c.grace) c.app->ws.abort();
    }
    settle({b.get()});
    auto wakes = [&](int ms) {
        std::map<std::string, size_t> n;
        for (const auto& body : push_bodies(lfd, "pf-", ms)) n[body.value("token", "")]++;
        return n;
    };
    const auto t0 = std::chrono::steady_clock::now();
    for (auto& c : cases) post(c, "-1");
    settle({b.get()});
    std::map<std::string, size_t> first;
    for (int i = 0; i < 30 && first.size() < cases.size(); i++) {
        for (const auto& [token, n] : wakes(100)) first[token] += n;
    }
    bool all = first.size() == cases.size();
    for (auto& c : cases) all = all && first[c.token] == 1;
    check("(the first message wakes every phone)", all);
    for (auto& c : cases) {
        if (c.how == NoCopy) b->send_bin(pace_mention(c.room, c.phone.peer, "")); else post(c, "-2");
    }
    settle({b.get()});
    bool read_both = true, waits = true;
    for (auto& c : cases) {
        const json r = deny_report(c.phone.peer);
        waits = waits && (c.channel ? r.value("push_servers", 0) : r.value("dm_waits", 0)) == 1;
        if (c.how == None) continue;
        c.fetch = login(c.phone, "fetch");
        c.fetch->send({{"type", "join"}, {"room", c.how == OtherRoom ? room_name("pf-elsewhere") : c.room}});
        if (c.how == ClosesUnread || c.how == OtherRoom) continue;
        read_both = read_both && next(*c.fetch, deposit(c, "-1")).has_value() &&
                    (c.how == NoCopy || next(*c.fetch, deposit(c, "-2")).has_value());
    }
    check("(a second message waits for each)", waits);
    check("(the fetch of the first is sent both)", read_both);
    for (auto& c : cases) {
        if (c.how != None && c.how != ClosesUnread) sync(*c.fetch);
        if (c.how == MissesLive) post(c, "-3");
    }
    settle({b.get()});
    for (auto& c : cases) {
        if (!c.fetch || c.how == StaysOpen) continue;
        if (c.how == Dies) {
            c.fetch->ws.abort();
        } else if (c.how == ReadsPlain) {
            c.fetch->ws.send_frame(0x8, "");
            c.fetch->ws.pump(2000);
        } else {
            c.fetch->ws.close_clean();
        }
    }
    for (auto& c : cases) {
        if (c.how == LaterPost) post(c, "-3");
    }
    settle({b.get()});
    const auto took = std::chrono::steady_clock::now() - t0;
    check("(all inside the ten seconds)", took < std::chrono::seconds(9));
    auto last = wakes(13000 - static_cast<int>(std::chrono::duration_cast<std::chrono::milliseconds>(took).count()));
    for (auto& c : cases) check(c.label, last[c.token] == c.wakes);
    for (auto& c : cases) {
        if (c.how == StaysOpen) c.fetch->ws.close_clean();
    }
    check("and once that fetch closes nothing is left to wake for", wakes(2500).empty());
    // The pace is the device's own still: only the app opening starts it over.
    check("the server keeps its pace", deny_report(cases[3].phone.peer).value("push_servers", 0) == 1 &&
                                           deny_report(cases[1].phone.peer).value("woken", false));
    for (auto& c : cases) pace_unregister(c.phone);
}

// A message that meets only a push fetch, with no earlier wake to wait behind: the fetch is
// handed it, the phone is woken for it only if that fetch does not prove it read it, and
// what it did not read is kept. Side by side, a phone a case.
static void pace_live_to_a_fetch(int lfd) {
    printf("push: a message that meets only a push fetch is read by it, or wakes the phone\n");
    enum How { Reads, Dies, ReadsDies, ClosesUnread, AppComes, AppDies };
    enum Kind { Dm, Json, Post, LockedPost, GracePost, GraceDm, GraceJson };
    struct Case {
        const char* name;
        const char* label;
        Kind kind;
        How how;
        Ident phone = {};
        std::string room = {}, token = {};
        Door door = {};
        std::unique_ptr<Peer> app = {}, fetch = {};
        bool locked() const { return kind == LockedPost || kind == GracePost; }
        bool post() const { return kind == Post || locked(); }
        bool ring() const { return kind == GraceDm || kind == GraceJson; }  // its message waits in its ring
        bool grace() const { return ring() || kind == GracePost; }
    };
    std::vector<Case> cases;
    auto b = login(Ident());
    auto add = [&](const char* name, Kind kind, How how, const char* label) {
        Case c{name, label, kind, how};
        c.token = std::string("pl-") + name + "-" + g_tag;
        if (c.locked()) {
            Ident owner, change;
            const std::string nonce = random_hex(16);
            c.room = genesis_server_id(owner.peer, nonce);
            b->send({{"type", "lock_put"}, {"server", c.room}, {"owner", ""},
                     {"links", base_link(c.room, c.door, change, owner, nonce, true)}});
            auto m = next_json(*b, typed("lock_chain")) ? join(*b, c.room, {{"door_proof", door_proof(*b, c.room, c.door)}}) : std::nullopt;
            check("(the poster proves the locked server's door)", m && m->value("proved", false));
        } else {
            c.room = kind == Post ? random_hex(16) : room_name(c.token);
            join(*b, c.room);
        }
        cases.push_back(std::move(c));
    };
    // First, so it all comes well inside a test build's five seconds of grace.
    add("gdm", GraceDm, Reads, "a DM for a session in grace that its fetch read wakes nothing");
    add("gdmdies", GraceDm, Dies, "a fetch killed before it read such a DM wakes the phone");
    add("gjson", GraceJson, Reads, "nor does the JSON form, which the ring does not keep for a fetch");
    add("gjsondies", GraceJson, Dies, "unread, that form wakes the phone too");
    add("gch", GracePost, Reads, "a post in a locked server whose door that session proved, read, pushes nothing");
    add("gchdies", GracePost, Dies, "unread, it is pushed");
    add("dm", Dm, Reads, "a DM the fetch read wakes nothing");
    add("dmdies", Dm, Dies, "a fetch killed before it read a DM wakes the phone");
    add("dmreaddies", Dm, ReadsDies, "and one killed after it read it, which may have shown nothing");
    add("dmunread", Dm, ClosesUnread, "so does one that closed before it read it");
    add("dmapp", Dm, AppComes, "an app that comes up beside the fetch is woken for nothing");
    add("dmappdies", Dm, AppDies, "one that died before it joined is woken");
    add("json", Json, Reads, "a JSON direct the fetch read wakes nothing");
    add("jsondies", Json, Dies, "unread, it wakes the phone");
    add("ch", Post, Reads, "a post the fetch read pushes nothing");
    add("chdies", Post, Dies, "a fetch killed before it read a post leaves its push");
    add("chreaddies", Post, ReadsDies, "and one killed after it read it");
    add("chunread", Post, ClosesUnread, "so does one that closed before it read it");
    add("chappdies", Post, AppDies, "and an app that died before it joined");
    add("lock", LockedPost, Dies, "a post in a locked server the fetch cannot see is pushed at once, as to a phone with none");
    for (auto& c : cases) {
        c.app = login3(c.phone, "new", 0);
        c.app->send({{"type", "register_push_token"}, {"token", c.token}, {"platform", "android"}});
        sync(*c.app);
        if (!c.grace()) c.app->send({{"type", "end"}});
    }
    for (auto& c : cases) {
        if (c.kind == GracePost) join(*c.app, c.room, {{"door_proof", door_proof(*c.app, c.room, c.door)}});
        if (c.ring()) join(*c.app, c.room);
        if (c.grace()) c.app->ws.abort(); else c.app->ws.close_clean();
    }
    for (auto& c : cases) {
        c.fetch = login(c.phone, "fetch");
        c.fetch->send({{"type", "join"}, {"room", c.room}});
        sync(*c.fetch);
        if (c.how == AppComes || c.how == AppDies) c.app = login(c.phone);
    }
    auto wakes = [&](int ms) {
        std::map<std::string, size_t> n;
        for (const auto& body : push_bodies(lfd, "pl-", ms)) n[body.value("token", "")]++;
        return n;
    };
    auto send_to = [&](const Case& c) {
        const std::string text = c.token + "-live";
        if (c.kind == Json || c.kind == GraceJson) {
            b->send({{"type", "direct"}, {"room", c.room}, {"target", c.phone.peer}, {"data", text}});
        } else {
            b->send_bin(c.post() ? channel_frame(c.room, c.phone.peer, "c", text) : frame(0x04, {c.room, c.phone.peer}, text));
        }
    };
    auto deposit = [&](const Case& c) { return bin(frame(0x06, {c.room, b->id.peer}, c.token + "-live")); };
    auto queued = [&](const Case& c) { return deny_report(c.phone.peer).value("queued_for", size_t{99}); };
    for (auto& c : cases) send_to(c);
    settle({b.get()});
    bool handed = true, kept = true;
    for (auto& c : cases) {
        if (c.how == Reads || c.how == ReadsDies) {
            handed = handed && next(*c.fetch, deposit(c)).has_value();
            sync(*c.fetch);
        }
        if (!c.ring()) kept = kept && queued(c) == 1;
    }
    check("the fetch is handed every message at once", handed);
    check("and a copy of each is kept", kept);
    auto early = wakes(1500);
    size_t woken = 0;
    for (auto& c : cases) woken += c.kind == LockedPost ? 0 : early[c.token];
    check("while the fetch is open nothing it was handed wakes the phone", woken == 0);
    auto& lock = *std::find_if(cases.begin(), cases.end(), [](const Case& c) { return c.kind == LockedPost; });
    sync(*lock.fetch);
    check("(that fetch is handed nothing of the locked server)", !got(*lock.fetch, deposit(lock)));
    for (auto& c : cases) {
        if (c.how == AppDies) c.app->ws.abort();
        if (c.how == Dies || c.how == ReadsDies || c.how == AppDies) c.fetch->ws.abort();
        if (c.how == Reads || c.how == ClosesUnread) c.fetch->ws.close_clean();
    }
    auto last = wakes(3000);
    for (auto& c : cases) {
        const size_t want = c.how == Reads || c.how == AppComes ? 0 : 1;
        check(c.label, last[c.token] + early[c.token] == want);
        if (!c.ring()) check("  and its copy " + std::string(c.how == Reads ? "is gone" : "is still kept"), queued(c) == (c.how == Reads ? 0 : 1));
    }
    for (auto& c : cases) {
        if (c.how == AppComes) {
            join(*c.app, c.room);
            check("and gets what its fetch may not have read", next(*c.app, deposit(c)).has_value());
            c.fetch->ws.close_clean();
            continue;
        }
        if (c.ring()) continue;
        auto again = login(c.phone, c.how == Reads ? "full" : "fetch");
        again->send({{"type", "join"}, {"room", c.room}});
        sync(*again);
        check(c.how == Reads ? "  an app joining after it gets no second copy" : "  the woken phone's fetch reads that copy",
              got(*again, deposit(c)) == (c.how != Reads));
        sync(*again);
        again->ws.close_clean();
    }
    check("nothing is woken after that", wakes(2500).empty());
    for (auto& c : cases) pace_unregister(c.phone);
}

// The sender cannot see a push fetch, so one changes nothing in what his message costs him:
// a direct within the 3 W a client counts for it, judged as a deposit to someone away.
static void pace_fetch_costs() {
    printf("push: a fetch in the room changes nothing in what a direct costs its sender\n");
    Ident away, fetching, grace;
    auto b = login3(Ident(), "new", 0);
    auto f = login(fetching, "fetch");
    auto app = login3(grace, "new", 0);
    const std::string room = room_name("pf-cost");
    join(*b, room);
    join(*app, room);
    app->ws.abort();
    auto g = login(grace, "fetch");
    for (auto* p : {f.get(), g.get()}) p->send({{"type", "join"}, {"room", room}});
    settle({f.get(), g.get()});
    auto cost = [&](const std::string& to, bool in_json = false) {
        const int64_t before = spent_of(b->id.peer), strangers = breaker_of(b->id.peer).value("strangers", int64_t(-1));
        if (in_json) {
            b->send({{"type", "direct"}, {"room", room}, {"target", to}, {"data", "pf-cost"}});
        } else {
            b->send_bin(frame(0x04, {room, to}, "pf-cost"));
        }
        sync(*b);
        return std::make_pair(spent_of(b->id.peer) - before, breaker_of(b->id.peer).value("strangers", int64_t(-1)) - strangers);
    };
    const int64_t s0 = spent_of(b->id.peer);
    sync(*b);
    const int64_t barrier = spent_of(b->id.peer) - s0;  // what cost() spends beside the direct
    const auto offline = cost(away.peer), fetched = cost(fetching.peer), held = cost(grace.peer);
    check("(a direct to someone away is judged as a stranger's deposit)", offline.second == 1);
    check("so is one a push fetch reads", fetched.second == 1);
    check("neither costs more than a client counts", offline.first - barrier <= 3 && fetched.first - barrier <= 3);
    check("nor does one for a session in grace with a fetch", held.second == 0 && held.first - barrier <= 3);
    const auto kept = cost(grace.peer, true);
    check("nor one kept because no ring keeps it for a fetch", kept.second == 0 && kept.first - barrier <= 3);
}

// The messages a push fetch once made the relay lose: every one is kept for the next fetch
// and wakes the phone. A phone a case, side by side.
static void pace_fetch_loses_nothing(int lfd) {
    printf("push: no message is lost to a fetch that died, owns no inbox, or a full ring\n");
    Ident taken, moved, posted, away, json_away, live, big_fetch, big_none, json_none, burst, master;
    auto b = login(Ident());
    auto token = [](const char* name) { return std::string("po-") + name + "-" + g_tag; };
    auto room = [](const char* name) { return room_name(std::string("po-") + name); };
    auto fetch_in = [](const Ident& id, const std::string& r) {
        auto f = login(id, "fetch");
        f->send({{"type", "join"}, {"room", r}});
        sync(*f);
        return f;
    };
    auto dm = [&](const std::string& r, const Ident& to, const std::string& text) { b->send_bin(frame(0x04, {r, to.peer}, text)); };
    auto json_dm = [&](const std::string& r, const Ident& to, const std::string& text) {
        b->send({{"type", "direct"}, {"room", r}, {"target", to.peer}, {"data", text}});
    };
    auto copy = [&](const std::string& r, const std::string& text) { return bin(frame(0x06, {r, b->id.peer}, text)); };
    auto queued = [](const Ident& id) { return deny_report(id.peer).value("queued_for", size_t{99}); };
    auto grace_in = [&](const Ident& id, const char* name) {
        auto app = login3(id, "new", 0);
        app->send({{"type", "register_push_token"}, {"token", token(name)}, {"platform", "android"}});
        sync(*app);
        join(*app, room(name));
        app->ws.abort();
    };
    std::map<std::string, size_t> woken;
    auto collect = [&](int ms) {
        for (const auto& body : push_bodies(lfd, "po-", ms)) woken[body.value("token", "")]++;
    };
    const std::string inbox = "inbox:" + master.peer;
    for (const char* name : {"taken", "moved", "posted", "bigfetch", "bignone", "jsonnone", "burst"}) join(*b, room(name));
    join(*b, inbox);
    const std::string server = random_hex(16);
    join(*b, server);
    pace_phone_away(taken, token("taken"));
    pace_phone_away(posted, token("posted"));
    pace_phone_away(away, token("inbox"));
    pace_phone_away(json_away, token("inboxjson"));
    pace_phone_away(burst, token("burst"));

    // Too big for a ring, or in a form no fetch reads: the session in grace cannot keep it.
    const std::string big(session::RING_MAX_BYTES + 1000, 'x');
    grace_in(big_fetch, "bigfetch");
    auto f = fetch_in(big_fetch, room("bigfetch"));
    dm(room("bigfetch"), big_fetch, big);
    sync(*b);
    f->ws.abort();
    grace_in(big_none, "bignone");
    dm(room("bignone"), big_none, big);
    sync(*b);
    grace_in(json_none, "jsonnone");
    json_dm(room("jsonnone"), json_none, "po-json");
    sync(*b);
    check("a DM too big for its session's ring is kept beside a fetch", queued(big_fetch) == 1);
    check("and with none", queued(big_none) == 1);
    check("so is a JSON direct", queued(json_none) == 1);

    // Its DMs change stamps as the session ends under a fresh login; a fetch takes them.
    grace_in(moved, "moved");
    dm(room("moved"), moved, "po-m1");
    dm(room("moved"), moved, "po-m2");
    sync(*b);
    check("(what its ring keeps has no second copy)", queued(moved) == 0);
    auto app = login3(moved, "new", 0);
    f = fetch_in(moved, room("moved"));
    check("(a fetch beside a fresh login is handed what its old session held)", got(*f, copy(room("moved"), "po-m2")));
    f->ws.abort();
    app->ws.abort();

    dm(room("taken"), taken, "po-t1");
    sync(*b);
    app = login(taken);
    f = fetch_in(taken, room("taken"));
    dm(room("taken"), taken, "po-t2");
    sync(*b);
    auto g = fetch_in(taken, room("taken"));
    check("(a second fetch takes the copy the first was handed)", got(*g, copy(room("taken"), "po-t2")) && queued(taken) == 0);
    f->ws.abort();
    g->ws.abort();
    sleep_ms(200);
    app->ws.abort();

    // A post its fetch took says nothing about the DMs of whoever wrote it.
    dm(room("posted"), posted, "po-p1");
    dm(room("posted"), posted, "po-p2");
    b->send_bin(channel_frame(server, posted.peer, "c", "po-p3"));
    sync(*b);
    app = login(posted);
    f = fetch_in(posted, server);
    f->ws.abort();
    join(*app, room("posted"));
    check("(the app reads the DMs beside it)", next(*app, copy(room("posted"), "po-p2")).has_value());
    app->ws.abort();

    // An inbox is its owners' alone: a fetch there is handed nothing, and hides nothing.
    auto in = fetch_in(away, inbox), in_json = fetch_in(json_away, inbox);
    dm(inbox, away, "po-i1");
    json_dm(inbox, json_away, "po-i2");
    auto app_in = login(live);
    join(*app_in, inbox);
    dm(inbox, live, "po-i3");
    json_dm(inbox, live, "po-i4");
    settle({b.get(), in.get(), in_json.get(), app_in.get()});
    check("a fetch in an inbox it owns none of is handed no direct",
          !got(*in, copy(inbox, "po-i1")) && !got(*in_json, copy(inbox, "po-i2")));
    check("the direct is kept, binary or JSON", queued(away) == 1 && queued(json_away) == 1);
    check("an app there that proved nothing changes as little as before: nothing is kept or handed over",
          queued(live) == 0 && !got(*app_in, copy(inbox, "po-i3")) && !got(*app_in, typed("direct", inbox)));

    f = fetch_in(burst, room("burst"));
    for (int i = 0; i < 90; i++) dm(room("burst"), burst, "po-b" + std::to_string(i));
    sync(*b);
    collect(3500);
    check("a DM two dead fetches were handed wakes the phone after the app died beside them", woken[token("taken")] == 2);
    check("so do DMs whose stamps changed when the app logged in", woken[token("moved")] == 2);
    check("but nothing for DMs the app did read", woken[token("posted")] == 2);
    check("each of the others wakes its phone once",
          woken[token("inbox")] == 1 && woken[token("inboxjson")] == 1 && woken[token("bigfetch")] == 1 &&
              woken[token("bignone")] == 1 && woken[token("jsonnone")] == 1);
    check("past 64 unanswered batches a wake goes at once", woken[token("burst")] == 1);
    sync(*f);
    f->ws.close_clean();
    check("a fetch that read them all late leaves only those it was never asked about", queued(burst) == 90 - FetchProof::MAX_OPEN);
    for (auto* p : {&in, &in_json}) (*p)->ws.abort();
    struct Next {
        const Ident* id;
        std::string room, text;
    };
    for (const Next& n : {Next{&away, inbox, "po-i1"}, Next{&json_away, inbox, "po-i2"}, Next{&big_fetch, room("bigfetch"), big},
                          Next{&big_none, room("bignone"), big}, Next{&json_none, room("jsonnone"), "po-json"}}) {
        auto again = fetch_in(*n.id, n.room);
        check("the next fetch is handed the one it was woken for", got(*again, copy(n.room, n.text)));
        again->ws.close_clean();
    }
    for (const Ident* id : {&taken, &moved, &posted, &away, &json_away, &big_fetch, &big_none, &json_none, &burst}) pace_unregister(*id);
}

static void test_push_pace_ends() {
    int lfd = hold_push_port();
    if (lfd < 0) return;
    pace_login_that_dies(lfd);
    pace_before_the_join(lfd);
    pace_quiet_direct(lfd);
    pace_fetch_reads(lfd);
    pace_live_to_a_fetch(lfd);
    pace_fetch_loses_nothing(lfd);
    pace_fetch_costs();
    pace_gone_token(lfd);
    pace_unregistered(lfd);
    close(lfd);
}

// A listed sender's wait and held push are skipped at their turn; another sender's go.
static void deny_identity_waiting_wakes() {
    printf("denylist: a listed identity's waiting wakes are never sent\n");
    int lfd = hold_push_port();
    if (lfd < 0) return;
    Ident listed, phone, member;
    const std::string dm_token = "deny-wait-" + g_tag, ch_token = "deny-held-" + g_tag;
    const std::string room = room_name("deny-wait"), room2 = room_name("deny-wait-2"), server = random_hex(16);
    pace_phone_away(phone, dm_token);
    pace_phone_away(member, ch_token);
    auto x = login(listed);
    auto y = login(Ident());
    join(*x, room);
    join(*x, server);
    join(*y, room2);
    settle({x.get(), y.get()});
    y->send_bin(frame(0x04, {room2, phone.peer}, "dw-1"));
    x->send_bin(pace_mention(server, member.peer, "dw-2"));
    const auto t0 = std::chrono::steady_clock::now();
    size_t woke = 0;
    for (const auto& b : push_bodies(lfd, g_tag, 1500)) woke += b.value("token", "") == dm_token || b.value("token", "") == ch_token;
    check("(both phones are woken once)", woke == 2);
    x->send_bin(frame(0x04, {room, phone.peer}, "dw-3"));
    x->send_bin(pace_mention(server, member.peer, "dw-4"));
    y->send_bin(frame(0x04, {room2, phone.peer}, "dw-5"));
    settle({x.get(), y.get()});
    check("(two wakes wait)", deny_report(phone.peer).value("dm_waits", 0) == 2);
    deny_set({{}, {listed.peer}, {}});
    check("(the sender is listed)", refused_with(*x, "account_denied"));
    check("(inside the debounce)", std::chrono::steady_clock::now() - t0 < std::chrono::seconds(9));
    size_t others = 0, his = 0;
    for (const auto& b : push_bodies(lfd, g_tag, 11000)) {
        (b.value("sender", "") == listed.peer ? his : others) += b.value("token", "") == dm_token || b.value("token", "") == ch_token;
    }
    check("the other sender's wake goes at the debounce's end", others == 1);
    check("the listed one's goes nowhere, DM or channel", his == 0);
    deny_clear();
    pace_unregister(phone);
    pace_unregister(member);
    close(lfd);
}
