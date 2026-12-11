#include <App.h>
#include <sodium.h>
#include <openssl/ssl.h>
#include <csignal>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <string>
#include <sys/stat.h>
#include <vector>

#include "config.h"
#include "state.h"
#include "crypto.h"
#include "drain.h"
#include "http_handlers.h"
#include "snapshot.h"
#include "ws_handler.h"

// src/usockets_ssl.c, the repaired uSockets TLS layer.
extern "C" const char hollow_tls_read_repair[];

static std::atomic<bool> should_shutdown{false};

// What the shutdown tick needs to end the process: the snapshot goes out
// first, then every loop handle closes so run() actually returns.
struct ShutdownCtx {
    RelayState* state = nullptr;
    uWS::SSLApp* app = nullptr;
    std::vector<struct us_timer_t*> timers;
};
static ShutdownCtx g_shutdown;

static void signal_handler(int /*sig*/) {
    should_shutdown.store(true);
}

// What the certificate reload tick compares against. A renewal rewrites the
// files under a running relay, and OpenSSL applies a replaced cert/key on an
// SSL_CTX to new connections only, so a renewal costs nothing and restarts
// nothing.
struct CertWatch {
    const Config* config = nullptr;
    uWS::SSLApp* app = nullptr;
    time_t cert_mtime = 0;
    time_t key_mtime = 0;
};
static CertWatch g_cert_watch;

static bool file_mtime(const std::string& path, time_t& out) {
    struct stat st;
    if (::stat(path.c_str(), &st) != 0) return false;
    out = st.st_mtime;
    return true;
}

// The pair is loaded into a scratch context first: a copy that catches the
// relay mid-write would otherwise install a certificate that does not match
// the key it is serving with, and there is no way back from that on a live
// context.
static bool reload_certificate(CertWatch* w) {
    SSL_CTX* scratch = SSL_CTX_new(TLS_server_method());
    if (!scratch) return false;
    bool ok = SSL_CTX_use_certificate_chain_file(scratch, w->config->cert_file.c_str()) == 1
        && SSL_CTX_use_PrivateKey_file(scratch, w->config->key_file.c_str(), SSL_FILETYPE_PEM) == 1
        && SSL_CTX_check_private_key(scratch) == 1;
    SSL_CTX_free(scratch);
    if (!ok) return false;

    auto* live = static_cast<SSL_CTX*>(w->app->getNativeHandle());
    if (!live) return false;
    return SSL_CTX_use_certificate_chain_file(live, w->config->cert_file.c_str()) == 1
        && SSL_CTX_use_PrivateKey_file(live, w->config->key_file.c_str(), SSL_FILETYPE_PEM) == 1
        && SSL_CTX_check_private_key(live) == 1;
}

int main(int argc, char** argv) {
    if (sodium_init() < 0) {
        fprintf(stderr, "Failed to initialize libsodium\n");
        return 1;
    }

    Config config = parse_args(argc, argv);

    fprintf(stderr, "========================================\n");
    fprintf(stderr, "Hollow Relay (uWebSockets C++)\n");
    fprintf(stderr, "Port: %d\n", config.port);
    fprintf(stderr, "TLS layer: %s\n", hollow_tls_read_repair);
    fprintf(stderr, "========================================\n");

    RelayState state;

    if (!state.license.load_from_file(config.keys_file) && !state.license.unread) {
        fprintf(stderr, "[main] No keys file, license system disabled\n");
    }
    // The report key rides the snapshot, so the reports file is judged after it.
    restore_from_fdstore(state, config.session_grace_secs);
    state.reports.load_from_file(config.reports_file);

    signal(SIGINT, signal_handler);
    signal(SIGTERM, signal_handler);

    auto app = uWS::SSLApp({
        .key_file_name = config.key_file.c_str(),
        .cert_file_name = config.cert_file.c_str(),
        .ssl_prefer_low_memory_usage = 1,
    });

    // Enable TLS session resumption (session tickets)
    // Reconnecting clients reuse cached session keys — ~10x faster handshake
    auto* ssl_ctx = static_cast<SSL_CTX*>(app.getNativeHandle());
    if (ssl_ctx) {
        SSL_CTX_set_session_cache_mode(ssl_ctx, SSL_SESS_CACHE_SERVER);
        SSL_CTX_sess_set_cache_size(ssl_ctx, 20000);
        fprintf(stderr, "[main] TLS session resumption enabled (cache: 20k)\n");
    }

    setup_ws_handler(app, state, config);
    setup_http_handlers(app, state, config);
    // After the snapshot (its list stands in for a missing or unreadable file) and before
    // the relay listens, so the first socket already meets the list.
    deny_start(state, config.denylist_file);

    g_shutdown.state = &state;
    g_shutdown.app = &app;

    // The live tests (test/run_live.sh) keep their relay on loopback.
#ifdef HOLLOW_RELAY_TEST_LOOPBACK
    app.listen("127.0.0.1", config.port, [&](auto* listen_socket) {
#else
    app.listen(config.port, [&](auto* listen_socket) {
#endif
        if (listen_socket) {
            fprintf(stderr, "[main] Listening on port %d (TLS)\n", config.port);

            auto* loop = reinterpret_cast<struct us_loop_t*>(uWS::Loop::get());

            // The buffer budget's settle point, after every loop iteration: a session
            // ring push never drops a buffered frame itself (session_bounds.h), because
            // it can run inside a loop over those buffers.
            uWS::Loop::get()->addPostHandler(&state, [&state](uWS::Loop*) {
                if (state.buffer_index.bytes() > MAX_BUFFER_TOTAL_BYTES) enforce_buffer_budget(state);
                // Devices a show taught the denylist, outside the handler that learned them.
                deny_settle(state);
            });

            // License reload timer (30s). A throw out of a uSockets callback ends the
            // process without its restart snapshot (HOL-SEC-203).
            auto* license_timer = us_create_timer(loop, 0, sizeof(RelayState*));
            *reinterpret_cast<RelayState**>(us_timer_ext(license_timer)) = &state;
            us_timer_set(license_timer, [](struct us_timer_t* t) {
                auto* s = *reinterpret_cast<RelayState**>(us_timer_ext(t));
                try {
                    if (s->license.try_reload(*s)) end_unlicensed_grace(*s);
                } catch (...) {
                    fprintf(stderr, "[license] reload failed, keeping the previous keys\n");
                }
            }, 30000, 30000);
            g_shutdown.timers.push_back(license_timer);

            // Denylist reload timer (2s): seconds from an edit to the refusal, no restart.
            struct DenyWatch {
                RelayState* state;
                const Config* config;
            };
            static DenyWatch deny_watch{&state, &config};
            auto* deny_timer = us_create_timer(loop, 0, sizeof(DenyWatch*));
            *reinterpret_cast<DenyWatch**>(us_timer_ext(deny_timer)) = &deny_watch;
            us_timer_set(deny_timer, [](struct us_timer_t* t) {
                auto* w = *reinterpret_cast<DenyWatch**>(us_timer_ext(t));
                try {
                    deny_tick(*w->state, w->config->denylist_file);
                } catch (...) {
                    fprintf(stderr, "[deny] reload failed, keeping the previous list\n");
                }
            }, 2000, 2000);
            g_shutdown.timers.push_back(deny_timer);

            // TLS certificate reload timer (60s)
            g_cert_watch.config = &config;
            g_cert_watch.app = &app;
            file_mtime(config.cert_file, g_cert_watch.cert_mtime);
            file_mtime(config.key_file, g_cert_watch.key_mtime);
            auto* cert_timer = us_create_timer(loop, 0, sizeof(CertWatch*));
            *reinterpret_cast<CertWatch**>(us_timer_ext(cert_timer)) = &g_cert_watch;
            us_timer_set(cert_timer, [](struct us_timer_t* t) {
                auto* w = *reinterpret_cast<CertWatch**>(us_timer_ext(t));
                time_t cert_m = 0, key_m = 0;
                if (!file_mtime(w->config->cert_file, cert_m)) return;
                if (!file_mtime(w->config->key_file, key_m)) return;
                if (cert_m == w->cert_mtime && key_m == w->key_mtime) return;
                if (!reload_certificate(w)) {
                    fprintf(stderr, "[main] TLS certificate reload failed, keeping the previous one\n");
                    return;
                }
                w->cert_mtime = cert_m;
                w->key_mtime = key_m;
                fprintf(stderr, "[main] TLS certificate reloaded\n");
            }, 60000, 60000);
            g_shutdown.timers.push_back(cert_timer);

            // The 120s signaling-room cleanup timer is GONE with the HTTP
            // /register + /bootstrap table it swept (see http_handlers.cpp).

            // Guest idle timeout timer (60s) — disconnect guests with no binary activity for 30 min
            auto* guest_timer = us_create_timer(loop, 0, sizeof(RelayState*));
            *reinterpret_cast<RelayState**>(us_timer_ext(guest_timer)) = &state;
            us_timer_set(guest_timer, [](struct us_timer_t* t) {
                auto* s = *reinterpret_cast<RelayState**>(us_timer_ext(t));
                auto now = std::chrono::steady_clock::now();
                std::vector<SSLWebSocket*> to_close;
                for (auto* ws : s->guest_sockets) {
                    auto* d = ws->getUserData();
                    auto idle = std::chrono::duration_cast<std::chrono::seconds>(
                        now - d->last_binary_activity).count();
                    if (idle >= GUEST_IDLE_SECS) {
                        to_close.push_back(ws);
                    }
                }
                for (auto* ws : to_close) {
                    ws->end(1008, "guest_idle");
                }
            }, 60000, 60000);
            g_shutdown.timers.push_back(guest_timer);

            // Offline message buffer TTL sweep (300s)
            auto* buffer_timer = us_create_timer(loop, 0, sizeof(RelayState*));
            *reinterpret_cast<RelayState**>(us_timer_ext(buffer_timer)) = &state;
            us_timer_set(buffer_timer, [](struct us_timer_t* t) {
                auto* s = *reinterpret_cast<RelayState**>(us_timer_ext(t));
                sweep_offline_buffer(*s);
                sweep_kill_list(*s);
                sweep_link_codes(*s);
                sweep_link_guesses(*s);
            }, 300000, 300000);
            g_shutdown.timers.push_back(buffer_timer);

            // Reports reach the disk within seconds of arriving, on the cadence
            // ReportsState::flush_if_due paces by file size. Guarded like the reloads:
            // a throw out of a uSockets callback ends the process without its snapshot.
            auto* reports_timer = us_create_timer(loop, 0, sizeof(RelayState*));
            *reinterpret_cast<RelayState**>(us_timer_ext(reports_timer)) = &state;
            us_timer_set(reports_timer, [](struct us_timer_t* t) {
                auto* s = *reinterpret_cast<RelayState**>(us_timer_ext(t));
                const auto now = std::chrono::steady_clock::now().time_since_epoch();
                try {
                    s->reports.flush_if_due(static_cast<uint64_t>(
                        std::chrono::duration_cast<std::chrono::milliseconds>(now).count()));
                } catch (...) {
                    fprintf(stderr, "[reports] save failed, keeping reports in memory\n");
                }
            }, 1000, 1000);
            g_shutdown.timers.push_back(reports_timer);

            // Door grace sweep (5s): a removed member stops seeing its server's room
            // within seconds of the grace, not minutes.
            auto* door_timer = us_create_timer(loop, 0, sizeof(RelayState*));
            *reinterpret_cast<RelayState**>(us_timer_ext(door_timer)) = &state;
            us_timer_set(door_timer, [](struct us_timer_t* t) {
                auto* s = *reinterpret_cast<RelayState**>(us_timer_ext(t));
                sweep_door_grace(*s);
            }, 5000, 5000);
            g_shutdown.timers.push_back(door_timer);

            // DM wakes held inside a debounce go when it ends (1s).
            auto* wake_timer = us_create_timer(loop, 0, sizeof(RelayState*));
            *reinterpret_cast<RelayState**>(us_timer_ext(wake_timer)) = &state;
            us_timer_set(wake_timer, [](struct us_timer_t* t) {
                send_held_wakes(**reinterpret_cast<RelayState**>(us_timer_ext(t)));
            }, 1000, 1000);
            g_shutdown.timers.push_back(wake_timer);

            // Shutdown check timer (1s). Every session's device is told to come
            // back after a spread wait, then the snapshot goes out while every
            // buffer is still intact; then the timers and app.close() (listen
            // socket plus every connection) release the loop, all in this tick.
            // Closing only the listen socket, as this once did, left the loop
            // alive on the timers and the open sockets until systemd's stop
            // timeout killed the process.
            auto* shutdown_timer = us_create_timer(loop, 0, sizeof(void*));
            us_timer_set(shutdown_timer, [](struct us_timer_t* t) {
                if (!should_shutdown.load()) return;
                fprintf(stderr, "[main] Shutting down...\n");
                drain::shutdown(
                    *g_shutdown.state,
                    [](const std::string& peer, const session::Session& s) -> SSLWebSocket* {
                        auto it = g_shutdown.state->peer_sockets.find(peer);
                        if (it == g_shutdown.state->peer_sockets.end()) return nullptr;
                        const PerSocketData* d = it->second->getUserData();
                        return d->superseded || d->sid != s.sid ? nullptr : it->second;
                    },
                    [](SSLWebSocket* ws, const std::string& hint) { ws->send(hint, uWS::OpCode::TEXT); },
                    [](uint32_t n) { return randombytes_uniform(n); },
                    [] { send_held_wakes(*g_shutdown.state, true); },
                    [] { snapshot_to_fdstore(*g_shutdown.state); },
                    [t] {
                        for (auto* pt : g_shutdown.timers) us_timer_close(pt);
                        g_shutdown.timers.clear();
                        us_timer_close(t);
                        g_shutdown.app->close();
                    });
            }, 1000, 1000);
        } else {
            fprintf(stderr, "[main] FATAL: Failed to listen on port %d\n", config.port);
            exit(1);
        }
    });

    app.run();

    // The wakes the stop sent go out before the worker dies with the process.
    if (!drain_pushes(std::chrono::seconds(3))) fprintf(stderr, "[main] Some push wakes were not sent before the stop\n");
    state.reports.save_if_dirty();
    fprintf(stderr, "[main] Hollow relay shut down\n");
    return 0;
}
