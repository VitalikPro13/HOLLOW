// The client floor (old_clients.h, client_version.h), included by test_relay_live.cpp after
// live_old_clients.inc: the floor variant runs a relay with the default floor (0.15, no
// CLIENT_FLOOR, no OLD_CLIENTS) and the forwarder BRK_FORWARDER_SEED names.

// A v3 login as `id` naming `app` (none when null), its answer kept whatever it is.
static std::unique_ptr<Peer> login_app(const Ident& id, const json& app, const std::string& mode = "full",
                                       const std::string& session = "new", uint64_t in_h = 0) {
    auto p = open_socket(id);
    p->send({{"type", "auth_hello"}});
    auto ch = next_json(*p, typed("auth_challenge"));
    if (!ch) return p;
    p->nonce = ch->value("nonce", "");
    const uint64_t ts = client_now_secs();
    json a = {{"type", "auth"}, {"v", 3}, {"peer_id", id.peer}, {"public_key", id.pub_b64}, {"timestamp", ts},
              {"nonce", p->nonce}, {"domain", g_domain}, {"session", session}, {"in_h", in_h},
              {"signature", id.sign(auth_v3_message(g_domain, p->nonce, id.peer, ts, mode, "", session, in_h))}};
    if (mode == "guest") a["guest"] = true;
    if (mode == "fetch") a["fetch"] = true;
    if (!app.is_null()) a["app"] = app;
    p->ws.counted = in_h;
    p->send(a);
    auto r = next_json(*p, json_where([](const json& j) {
        const std::string t = j.value("type", "");
        return t == "auth_ok" || t == "auth_failed" || t == "resumed";
    }));
    p->answer = r ? *r : json::object();
    const std::string t = p->answer.value("type", "");
    p->ok = t == "auth_ok" || t == "resumed";
    p->sid = t == "resumed" ? session : p->answer.value("sid", "");
    return p;
}

// Whether `p` was refused below the floor as an app that named no version: the breaker's pause
// of a day 0.14 and 0.15.0 understand, then 1008 client_outdated.
static bool refused_unnamed(Peer& p) {
    const json want = {{"type", "auth_failed"}, {"error", "cooldown"}, {"after_ms", old_clients::WAIT_MS}};
    return !p.ok && p.answer == want && refused_as_old(p);
}

// A refused login never hears its kill signals, so a device a phrase-signed destroy order
// waits for is let in below the floor; a junk deposit buys nothing.
static void floor_kill_order_reaches_a_refused_device() {
    Ident a_id, b_id;
    auto a = login_app(a_id, "0.16");
    const std::string blob = park_own_order(*a, a_id, b_id);
    auto b = login3(b_id, "new", 0);
    check("floor_kill_order: the device it waits for logs in below the floor", b->ok);
    check("floor_kill_order_delivered: and is handed the order", handed_order(*b, blob));
    auto bf = login_app(b_id, json(), "fetch", "none");
    check("floor_kill_order_fetch: so is its fetch socket", bf->ok);
    auto bv = login_v2_any(b_id);
    check("floor_kill_order_v2: and its login without a session, as 0.12.0 logs in", bv->ok && handed_order(*bv, blob));

    Ident c_id;
    a->send({{"type", "kill_deposit"}, {"blob", "AAAA"}, {"issued_at_ms", wall_ms()}, {"targets", json::array({c_id.peer})}});
    next_json(*a, typed("kill_deposited"));
    auto c = login3(c_id, "new", 0);
    check("floor_kill_junk: an opaque deposit buys no login", refused_unnamed(*c));
}

static void test_client_floor() {
    printf("the client floor (default 0.15)\n");
    const std::string room = room_name("floor-room");

    Ident a_id;
    auto a = login_app(a_id, "0.15");
    check("floor_named_login: an app naming 0.15 gets a session", a->ok && is_sid(a->sid));
    check("floor_announced: auth_ok tells it the floor", a->answer.value("client_floor", "") == "0.15");
    check("and it joins", join(*a, room, {{"pv", 2}}).has_value() && !a->ws.closed());

    auto b = login3(Ident(), "new", 0);
    check("floor_unnamed_refused: an app naming no version (0.14, 0.15.0) is told to wait a day, then closed",
          refused_unnamed(*b));
    auto c = login_app(Ident(), "0.14");
    check("floor_named_old_refused: one naming 0.14 is told the floor, then closed",
          !c->ok && c->answer.value("error", "") == "client_outdated" &&
              c->answer.value("client_floor", "") == "0.15" && refused_as_old(*c));
    for (const char* misshapen : {"0.15-beta", "0.16.0-rc1", "0.16.00"}) {
        auto d = login_app(Ident(), misshapen);
        check(std::string("floor_malformed_named: a mark not shaped like a version is told the floor: ") + misshapen,
              !d->ok && d->answer.value("error", "") == "client_outdated" &&
                  d->answer.value("client_floor", "") == "0.15" && refused_as_old(*d));
    }
    auto dp = login_app(Ident(), "0.15.1");
    check("floor_patch_named: a 0.15 patch naming its full version passes", dp->ok);
    auto e = login_app(Ident(), 15);
    check("floor_app_type: an app that is no string refuses the frame",
          !e->ok && e->answer.value("error", "") == "Authentication failed");
    auto f = login_app(Ident(), "1.0");
    check("floor_newer_major: 1.0 is past 0.15", f->ok && f->answer.value("client_floor", "") == "0.15");

    // A push fetch socket names its version itself.
    Ident g_id;
    auto gf = login_app(g_id, json(), "fetch", "none");
    check("floor_fetch_unnamed: a fetch login naming no version is refused", refused_unnamed(*gf));
    auto gf2 = login_app(g_id, "0.16", "fetch", "none");
    check("floor_fetch_named: one naming 0.16 passes and is told the floor",
          gf2->ok && gf2->answer.value("client_floor", "") == "0.15");

    // A resume is a login: judged by the version it names.
    a->ws.abort();
    auto a_old = login3(a_id, a->sid, a->ws.counted);
    check("floor_resume_unnamed: a resume naming no version is refused", refused_unnamed(*a_old));
    auto a2 = login_app(a_id, "0.15", "full", a->sid, a->ws.counted);
    check("floor_resume_named: the session survived it, and a resume naming 0.15 is told the floor",
          resumed(*a2) && a2->answer.value("client_floor", "") == "0.15");

    // Neither the media forwarder nor a guest runs an app.
    auto fw = login_v2_any(forwarder_ident());
    check("floor_forwarder: the configured forwarder logs in naming no version, told the floor",
          fw->ok && fw->answer.value("client_floor", "") == "0.15");
    auto h = login_app(Ident(), json(), "guest", "none");
    check("floor_guest: so does a guest", h->ok && h->answer.value("client_floor", "") == "0.15");

    check("the 0.15 app stayed throughout", sync(*a2) && !a2->ws.closed());

    floor_kill_order_reaches_a_refused_device();
}
