// Apps before 0.14 (old_clients.h), included by test_relay_live.cpp before main: the refuse
// variant runs a relay with CLIENT_FLOOR=0.14 (these apps name no version) and the forwarder
// BRK_FORWARDER_SEED names; every other variant admits old apps, as its cases join the way they did. The
// restart case (old_clients_restart) runs under fdstore_restart.py, an admitting relay
// handing its sessions to a refusing one.

// A v2 login as `id` in `mode`, its answer kept whatever it is.
static std::unique_ptr<Peer> login_v2_any(const Ident& id, const std::string& mode = "full") {
    auto p = open_socket(id);
    p->send({{"type", "auth_hello"}});
    auto ch = next_json(*p, typed("auth_challenge"));
    if (!ch) return p;
    p->nonce = ch->value("nonce", "");
    const uint64_t ts = client_now_secs();
    json a = {{"type", "auth"}, {"v", 2}, {"peer_id", id.peer}, {"public_key", id.pub_b64}, {"timestamp", ts},
              {"nonce", p->nonce}, {"domain", g_domain},
              {"signature", id.sign(auth_v2_message(g_domain, p->nonce, id.peer, ts, mode, ""))}};
    if (mode == "guest") a["guest"] = true;
    if (mode == "fetch") a["fetch"] = true;
    p->send(a);
    auto r = next_json(*p, json_where([](const json& j) {
        return j.value("type", "") == "auth_ok" || j.value("type", "") == "auth_failed";
    }));
    p->answer = r ? *r : json::object();
    p->ok = p->answer.value("type", "") == "auth_ok";
    return p;
}

static Ident forwarder_ident() {
    Ident fwd;
    unsigned char seed[crypto_sign_SEEDBYTES];
    memset(seed, BRK_FORWARDER_SEED, sizeof(seed));
    crypto_sign_seed_keypair(fwd.pk, fwd.sk, seed);
    unsigned char proto[36] = {0x08, 0x01, 0x12, 0x20};
    memcpy(proto + 4, fwd.pk, 32);
    fwd.pub_b64 = b64(proto, sizeof(proto));
    fwd.peer = derive_peer_id(fwd.pub_b64);
    return fwd;
}

// Whether `p` was refused as an old app: closed 1008 `client_outdated`.
static bool refused_as_old(Peer& p) {
    return closed_by_relay(p) && p.ws.close_code == 1008 && p.ws.close_reason == "client_outdated";
}

// Whether `viewer` heard anything of `peer` in `room`: a frame or a batch naming it.
static bool heard_of(Peer& viewer, const std::string& room, const std::string& peer) {
    sync(viewer);
    bool heard = false;
    for (auto it = viewer.ws.inbox.begin(); it != viewer.ws.inbox.end();) {
        auto j = as_json(*it);
        if (j && j->value("room", "") == room && (j->value("peer_id", "") == peer || j->dump().find(peer) != std::string::npos)) {
            heard = true;
        }
        it = viewer.ws.inbox.erase(it);
    }
    return heard;
}

// A DestroyIdentity of `m`'s whole identity, signed by the master and the recovery key `r`,
// as node/crypto_handler.rs builds it, base64 of its JSON.
static std::string own_kill_blob(const Ident& m, const Ident& r, int64_t at) {
    kill_order::Order o;
    o.master_peer_id = m.peer;
    o.issued_at_ms = at;
    const std::string p = kill_order::payload(o);
    const json j = {{"master_pubkey_b64", m.pub_b64}, {"master_peer_id", m.peer}, {"issued_at_ms", at},
                    {"targets", json::array()}, {"notify_friends", false}, {"sig_b64", m.sign(p)},
                    {"r_pub", b64(r.pk, 32)}, {"sig_r", r.sign(p)}};
    const std::string text = j.dump();
    return b64(reinterpret_cast<const unsigned char*>(text.data()), text.size());
}

// Parks, from `a`, a phrase-signed destroy order for its sibling `b_id`: `a` shows the relay
// their identity's roster first, so the order takes the proven slot. The order's blob.
static std::string park_own_order(Peer& a, const Ident& a_id, const Ident& b_id) {
    Ident m, r;
    const int64_t at = wall_ms();
    roster::Roster held = roster::Roster::named(m.peer);
    held.r_pub = b64(r.pk, 32);
    roster::Recovery rec;
    rec.at_ms = at - 5000;
    rec.keep = {a_id.peer, b_id.peer};
    std::sort(rec.keep.begin(), rec.keep.end());
    const std::string rp = roster::recovery_payload(m.peer, held.r_pub, rec.at_ms, rec.keep, false);
    rec.sig_r = r.sign(rp);
    rec.sig_m = m.sign(rp);
    held.recoveries.push_back(rec);
    for (const Ident* d : {&a_id, &b_id}) held.consents.push_back({d->peer, d->sign(roster::consent_payload(m.peer, d->peer))});
    join(a, "inbox:" + m.peer, {{"pv", 2}, {"inbox_roster", json::parse(roster::to_json(held).dump())}});
    const std::string blob = own_kill_blob(m, r, at);
    a.send({{"type", "kill_deposit"}, {"blob", blob}, {"issued_at_ms", at}, {"targets", json::array({b_id.peer})}});
    auto stored = next_json(a, typed("kill_deposited"));
    check("(the phrase-signed order is parked)", stored && stored->value("stored", 0) == 1);
    return blob;
}

// Whether `p` is handed the destroy order `blob`.
static bool handed_order(Peer& p, const std::string& blob) {
    return next_json(p, json_where([&](const json& j) {
               return j.value("type", "") == "kill_signal" && j.value("blob", "") == blob;
           })).has_value();
}

// An old app a phrase-signed destroy order waits for hears it before any refusal, and gets
// nothing else: 0.12.0, the one release that logs in full without a session and knows
// `kill_signal`, was refused at the login and never heard it.
static void old_clients_hear_their_destroy_order(Peer& a, const Ident& a_id, const std::string& room) {
    Ident b_id;
    const std::string blob = park_own_order(a, a_id, b_id);
    auto b = login_v2_any(b_id);
    check("old_clients_kill_login: a full login without a session passes for a waiting order", b->ok);
    check("old_clients_kill_delivered: and is handed it", handed_order(*b, blob));
    auto bf = login_v2_any(b_id, "fetch");
    check("old_clients_kill_fetch: so is its fetch socket", bf->ok && handed_order(*bf, blob));
    bf->send({{"type", "join"}, {"room", room}});
    check("old_clients_kill_marks: whose join without pv is refused, the login having marked it", refused_as_old(*bf));

    // 0.12.0 joins its rooms before it reads anything: the order still goes out first.
    auto b2 = login_v2_any(b_id);
    b2->send({{"type", "join"}, {"room", room}});
    check("old_clients_kill_join_refused: its full join is refused", b2->ok && refused_as_old(*b2));
    check("old_clients_kill_before_close: the order came before the close", handed_order(*b2, blob));
    check("and no members answer did", !got(*b2, typed("members", room)));
    auto b3 = login3(b_id, "new", 0);
    b3->send({{"type", "join"}, {"room", room}});
    check("old_clients_kill_v3_join: a 0.13 app hears it before its join is refused too",
          b3->ok && refused_as_old(*b3) && handed_order(*b3, blob));
    check("the room heard nothing of it", !heard_of(a, room, b_id.peer));

    auto b4 = login_v2_any(b_id);
    b4->send({{"type", "kill_ack"}});
    check("(it acks the order)", b4->ok && sync(*b4));
    auto b5 = login_v2_any(b_id);
    check("old_clients_kill_acked: with nothing waiting the login is refused again", !b5->ok && refused_as_old(*b5));

    Ident c_id;
    a.send({{"type", "kill_deposit"}, {"blob", "AAAA"}, {"issued_at_ms", wall_ms()}, {"targets", json::array({c_id.peer})}});
    auto stored = next_json(a, typed("kill_deposited"));
    check("(an opaque deposit is parked)", stored && stored->value("stored", 0) == 1);
    auto c = login_v2_any(c_id);
    check("old_clients_kill_junk: an opaque deposit buys no login",
          !c->ok && c->answer.value("error", "") == "client_outdated" && refused_as_old(*c));
}

static void test_old_clients_refused() {
    printf("apps before 0.14 are refused (CLIENT_FLOOR=0.14)\n");
    const std::string room = room_name("old-room");

    // A 0.14 app: a session, and joins that say pv:2.
    Ident a_id;
    auto a = login3(a_id, "new", 0);
    check("floor_014_announced: a relay holding 0.14 tells it so", a->answer.value("client_floor", "") == "0.14");
    auto ma = join(*a, room, {{"pv", 2}});
    check("old_clients_pv2_join_works: a 0.14 app joins with pv:2", a->ok && ma.has_value() && !a->ws.closed());

    // A 0.13 app: a session too, but its join has no pv.
    Ident b_id;
    auto b = login3(b_id, "new", 0);
    const std::string sid = b->sid;
    b->send({{"type", "join"}, {"room", room}});
    auto hint = next_json(*b, typed("reconnect"));
    check("old_clients_hint: it is told to wait a day as a breaker pause",
          hint && hint->value("after_ms", uint64_t{0}) == old_clients::WAIT_MS && hint->value("breaker", false));
    check("old_clients_join_refused: then closed 1008 client_outdated", refused_as_old(*b));
    check("it never had a members answer", !got(*b, typed("members", room)));
    check("the room heard nothing of it", !heard_of(*a, room, b_id.peer));
    auto b2 = login3(b_id, sid, 0);
    check("old_clients_session_ended: its session is gone", b2->ok && !resumed(*b2));

    // pv of the wrong JSON type is no pv:2.
    b2->send({{"type", "join"}, {"room", room}, {"pv", "2"}});
    check("a pv of \"2\" is refused too", refused_as_old(*b2));

    // Its push fetch socket is refused now; a device never refused fetches as before.
    auto bf = login_v2_any(b_id, "fetch");
    bf->send({{"type", "join"}, {"room", room}});
    check("old_clients_fetch_marked: the refused device's fetch join is refused", bf->ok && refused_as_old(*bf));
    Ident c_id;
    auto cf = login_v2_any(c_id, "fetch");
    cf->send({{"type", "join"}, {"room", room}});
    check("old_clients_fetch_unmarked: a 0.14 fetch join without pv passes", cf->ok && sync(*cf) && !cf->ws.closed());

    // Updated, the device joins with pv:2: its fetch socket is let in again.
    auto b3 = login3(b_id, "new", 0);
    check("updated, it joins with pv:2", join(*b3, room, {{"pv", 2}}).has_value() && !b3->ws.closed());
    auto bf2 = login_v2_any(b_id, "fetch");
    bf2->send({{"type", "join"}, {"room", room}});
    check("old_clients_fetch_cleared: then its fetch join without pv passes", bf2->ok && sync(*bf2) && !bf2->ws.closed());

    // A fetch join with pv:2 (0.15) clears the mark too.
    Ident d_id;
    auto d = login3(d_id, "new", 0);
    d->send({{"type", "join"}, {"room", room}});
    check("a second old app is refused", refused_as_old(*d));
    auto df = login_v2_any(d_id, "fetch");
    df->send({{"type", "join"}, {"room", room}, {"pv", 2}});
    check("its fetch join with pv:2 passes", df->ok && sync(*df) && !df->ws.closed());
    auto df2 = login_v2_any(d_id, "fetch");
    df2->send({{"type", "join"}, {"room", room}});
    check("old_clients_fetch_pv2_clears: and clears the mark", df2->ok && sync(*df2) && !df2->ws.closed());

    // An app before 0.12.1 logs in full without a session: refused at the login.
    Ident e_id;
    auto e = login_v2_any(e_id);
    check("old_clients_v2_login_refused: a full login without a session is refused",
          !e->ok && e->answer.value("error", "") == "client_outdated" && refused_as_old(*e));
    // A 0.12.0 phone's push fetch socket shows no version either: the refusal marked it.
    auto ef = login_v2_any(e_id, "fetch");
    ef->send({{"type", "join"}, {"room", room}});
    check("old_clients_v2_login_marks: then its fetch join without pv is refused", ef->ok && refused_as_old(*ef));

    // The media forwarder logs in that way and joins its own room without pv.
    const Ident fwd = forwarder_ident();
    auto f = login_v2_any(fwd);
    check("old_clients_forwarder_login: the configured forwarder's v2 login passes", f->ok);
    auto mf = join(*f, "fwd:" + fwd.peer);
    check("old_clients_forwarder_room: and its join of its own room without pv",
          mf.has_value() && sync(*f) && !f->ws.closed());
    f->send({{"type", "join"}, {"room", room}});
    check("any other join of it without pv is refused", refused_as_old(*f));

    // Another socket's pv-less join of the forwarder's room is an old app's.
    auto g = login3(Ident(), "new", 0);
    g->send({{"type", "join"}, {"room", "fwd:" + fwd.peer}});
    check("old_clients_member_fwd_join: a member's join of a fwd room without pv is refused", refused_as_old(*g));

    // The public-channel web viewer logs in as a guest and joins without pv; no app logs in
    // as a guest, so a guest join is never an old app's, nor does a guest's id clear a mark.
    auto h = login_v2_any(Ident(), "guest");
    h->send({{"type", "join"}, {"room", room}});
    check("old_clients_guest_join: a guest join without pv passes", h->ok && sync(*h) && !h->ws.closed());
    Ident x_id;
    auto x = login3(x_id, "new", 0);
    x->send({{"type", "join"}, {"room", room}});
    check("(a third old app is refused)", refused_as_old(*x));
    auto xg = login_v2_any(x_id, "guest");
    xg->send({{"type", "join"}, {"room", room}, {"pv", 2}});
    check("(its key logs in as a guest and joins with pv:2)", xg->ok && sync(*xg) && !xg->ws.closed());
    auto xf = login_v2_any(x_id, "fetch");
    xf->send({{"type", "join"}, {"room", room}});
    check("old_clients_guest_clears_nothing: its fetch join without pv is still refused", xf->ok && refused_as_old(*xf));

    old_clients_hear_their_destroy_order(*a, a_id, room);

    check("the 0.14 app stayed throughout", sync(*a) && !a->ws.closed());
}

// The other variants: an operator who admits old apps lets both shapes in.
static void test_old_clients_admitted() {
    printf("apps before 0.14 with OLD_CLIENTS=admit\n");
    const std::string room = room_name("old-admit");
    auto v2 = login_v2_any(Ident());
    check("old_clients_admit_login: a full v2 login passes", v2->ok);
    check("floor_admit_untold: a relay admitting every app tells no floor", !v2->answer.contains("client_floor"));
    auto v3 = login3(Ident(), "new", 0);
    check("nor on a session", v3->ok && !v3->answer.contains("client_floor"));
    auto m = join(*v2, room);
    check("old_clients_admit_join: a join without pv passes", m.has_value() && sync(*v2) && !v2->ws.closed());
}

// Across a restart that turns old apps away (fdstore_restart.py: the first relay admits
// them, the next refuses, as a 0.15 deploy does): a restored session resumes only if its
// socket took presence batches; any other logs in afresh and its next join is judged.
static void old_clients_restart(const std::string& dir) {
    printf("apps before 0.14 across a restart that starts refusing them\n");
    const std::string room = room_name("old-restart");
    Ident n_id, o_id, q_id, w_id;
    auto watcher = login3(w_id, "new", 0);
    join(*watcher, room, {{"pv", 2}});
    // A 0.14 app, a 0.13 app (admitted here) and a 0.14 app that never joined.
    auto n = login3(n_id, "new", 0);
    auto o = login3(o_id, "new", 0);
    auto q = login3(q_id, "new", 0);
    auto mn = join(*n, room, {{"pv", 2}});
    auto mo = join(*o, room);
    check("(the admitting relay lets both in)", mn.has_value() && mo.has_value() && !o->ws.closed());
    settle({n.get(), o.get(), q.get(), watcher.get()});
    const uint64_t n_read = n->ws.counted, o_read = o->ws.counted, q_read = q->ws.counted,
                   w_read = watcher->ws.counted;

    write_text_file(dir + "/ready", "1");
    std::string port;
    if (!wait_for_file(dir + "/port2", port, 30000)) {
        check("the relay came back", false);
        return;
    }
    g_port = atoi(port.c_str());

    auto n2 = login3(n_id, n->sid, n_read);
    check("old_clients_restart_pv2_resumes: a restored 0.14 session resumes and proves again",
          resumed(*n2) && n2->answer.value("reprove", false));
    auto m = join(*n2, room, {{"pv", 2}});
    check("old_clients_restart_pv2_kept: its pv:2 join is kept", m.has_value() && sync(*n2) && !n2->ws.closed());

    auto o2 = login3(o_id, o->sid, o_read);
    check("old_clients_restart_old_refused: a restored 0.13 session does not resume",
          o2->ok && !resumed(*o2) && o2->answer.value("resume_failed", "") == "unknown" && o2->sid != o->sid);
    o2->send({{"type", "join"}, {"room", room}});
    check("old_clients_restart_old_join: its fresh login's join is refused", refused_as_old(*o2));

    auto q2 = login3(q_id, q->sid, q_read);
    check("old_clients_restart_unjoined: a restored session that never joined logs in afresh",
          q2->ok && !resumed(*q2) && q2->answer.value("resume_failed", "") == "unknown");
    check("and its pv:2 join passes", join(*q2, room, {{"pv", 2}}).has_value() && sync(*q2) && !q2->ws.closed());

    auto w2 = login3(w_id, watcher->sid, w_read);
    check("the 0.14 watcher resumes too", resumed(*w2));
    join(*w2, room, {{"pv", 2}});
    check("and the room never hears of the 0.13 app", !heard_of(*w2, room, o_id.peer));
}
