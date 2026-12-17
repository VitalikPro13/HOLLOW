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

static void test_push_pace_ends() {
    int lfd = hold_push_port();
    if (lfd < 0) return;
    pace_login_that_dies(lfd);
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
