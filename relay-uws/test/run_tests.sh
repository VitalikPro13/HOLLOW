#!/bin/bash
# Builds and runs every relay unit test, then the live tests (run_live.sh). SANITIZE=1
# builds them with AddressSanitizer and UBSan, which is how the kill list's
# use-after-free (HOL-SEC-070 follow-up) was caught; run both before a relay deploy.
#   bash run_tests.sh            (from relay-uws/test, needs g++, libsodium, OpenSSL;
#                                 the live tests also zlib and the uWebSockets submodules)
#   SANITIZE=1 bash run_tests.sh
#   RELAY_TESTS_KEEP=<dir>   build and log there and keep it (the live clients' logs too)
#   RELAY_SODIUM=static      link libsodium.a, as the signed release relay does
cd "$(dirname "$0")" || exit 1
out=${RELAY_TESTS_KEEP:-$(mktemp -d)}
mkdir -p "$out"
flags="-std=c++17 -O1"
if [ "${SANITIZE:-0}" = 1 ]; then
    flags="$flags -g -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer"
fi
fail=0
run() {
    local name=$1
    shift
    if ! g++ $flags -I../src "$name.cpp" "$@" -o "$out/$name" 2> "$out/$name.build"; then
        echo "BUILD FAIL $name"
        head -20 "$out/$name.build"
        fail=1
        return
    fi
    # A test that hangs fails: a relay that cannot exit is down until SIGKILL.
    timeout 120 "$out/$name" > "$out/$name.log" 2>&1
    local rc=$?
    if [ $rc = 0 ]; then
        echo "pass $name ($(grep -c '  ok' "$out/$name.log") checks)"
    else
        if [ $rc = 124 ]; then echo "FAIL $name (hung, killed after 120 s)"; else echo "FAIL $name"; fi
        grep -v '  ok' "$out/$name.log" | head -30
        fail=1
    fi
}
SODIUM_LIB=-lsodium
[ "${RELAY_SODIUM:-}" = static ] && SODIUM_LIB=-l:libsodium.a
export SODIUM_LIB
LIBS="$SODIUM_LIB -lcrypto"
run test_auth_frame
run test_binary_frame
run test_breaker
run test_chan_pace
run test_client_json
run test_conn_book
run test_conn_limits
run test_conn_rate
run test_conn_rate_exempt
run test_deny_list
run test_derive_peer_id ../src/crypto.cpp $LIBS
run test_door_room ../src/crypto.cpp $LIBS
run test_fair_share
run test_fwd_room
run test_join_lock ../src/crypto.cpp $LIBS
run test_kill_list
run test_kill_order ../src/crypto.cpp $LIBS
run test_license_pool
run test_operator_note
run test_link_guess
run test_old_clients
run test_login_window
run test_online_people
run test_push_queue -pthread
run test_relay_validators ../src/crypto.cpp $LIBS
run test_reports ../src/reports.cpp ../src/crypto.cpp $LIBS
run test_ring_auth
run test_ring_evict
run test_roster ../src/crypto.cpp $LIBS
run test_roster_check ../src/crypto.cpp $LIBS
run test_send_budget
run test_server_stats
run test_session
run test_sib_mute
# state.h includes App.h, so the session bounds need the uWebSockets headers.
if [ -f ../uWebSockets/src/App.h ] && [ -f ../uSockets/src/libusockets.h ]; then
    run test_session_bounds -std=c++20 -I../uWebSockets/src -I../uSockets/src
    run test_session_hostile -std=c++20 -I../uWebSockets/src -I../uSockets/src
else
    echo "skip test_session_bounds (no uWebSockets/uSockets sources; git submodule update --init)"
    echo "skip test_session_hostile (no uWebSockets/uSockets sources)"
fi
run test_presence_batch
run test_presence_view $LIBS
run test_push_pref
run test_snapshot_codec
run test_turn_uris
run test_wake_pace
# The TURN port lock against real packets in a namespace of its own; it needs root and
# says skip without it.
timeout 120 bash test_turn_port_lock.sh > "$out/test_turn_port_lock.log" 2>&1 || fail=1
grep -E '^(pass|skip|FAIL)' "$out/test_turn_port_lock.log" || { echo "FAIL test_turn_port_lock"; fail=1; }
grep -E '^  FAIL' "$out/test_turn_port_lock.log"
# The fuzz targets (../fuzz) replayed over their seeds and every input that once broke
# one; libFuzzer itself runs them in ClusterFuzzLite (.clusterfuzzlite).
replay() {
    local name=$1
    shift
    if ! g++ $flags -I../src "../fuzz/$name.cpp" ../fuzz/replay_main.cpp "$@" -o "$out/$name" 2> "$out/$name.build"; then
        echo "BUILD FAIL $name"
        head -20 "$out/$name.build"
        fail=1
        return
    fi
    if timeout 300 "$out/$name" "$out/seeds/$name" "../fuzz/regressions/$name" > "$out/$name.log" 2>&1; then
        echo "pass $name ($(grep -o 'replayed [0-9]* inputs' "$out/$name.log"))"
    else
        echo "FAIL $name"
        tail -20 "$out/$name.log"
        fail=1
    fi
}
if python3 ../fuzz/make_seeds.py "$out/seeds" && mkdir -p "$out/seeds/fuzz_snapshot_codec" &&
    g++ -std=c++17 -O1 -I../src ../fuzz/gen_snapshot_seeds.cpp -o "$out/gen_snapshot_seeds" &&
    "$out/gen_snapshot_seeds" "$out/seeds/fuzz_snapshot_codec"; then
    replay fuzz_auth_frame ../src/crypto.cpp $LIBS
    replay fuzz_binary_frame
    replay fuzz_client_json
    replay fuzz_crypto_inputs ../src/crypto.cpp $LIBS
    replay fuzz_deny_list
    replay fuzz_join_lock
    replay fuzz_kill_order
    replay fuzz_ring_auth
    replay fuzz_roster
    replay fuzz_snapshot_codec
else
    echo "FAIL fuzz seeds (make_seeds.py or gen_snapshot_seeds)"
    fail=1
fi
# uSockets' TLS layer builds only through src/usockets_ssl.c, which carries its repair.
if grep -nE 'uSockets/src/crypto/openssl\.c|eventing/libuv crypto/openssl' ../CMakeLists.txt run_live.sh \
    ../bench/macos/build.sh ../../scripts/resume_e2e.sh | grep -v ':\s*#'; then
    echo "FAIL a relay build compiles uSockets' crypto/openssl.c without its repair"
    fail=1
else
    echo "pass every relay build takes the repaired TLS layer"
fi
# The repair rests on how these uSockets files read and move a socket (src/usockets_ssl.c
# says why): an update to either re-checks that file and its test, then moves this pin.
sha() { sha256sum "$@" 2> /dev/null || shasum -a 256 "$@"; }
pinned="fae56e4a7ca0d85111226a7d7692a298b944fb16cec91f6e5e9876821792f90a  ../uSockets/src/crypto/openssl.c
1fbdd2a10a0bb67778971f14eb8e16a31cd4db37a0a9391c4d0f7c559cf0f1e0  ../uSockets/src/context.c"
if [ "$(sha ../uSockets/src/crypto/openssl.c ../uSockets/src/context.c)" = "$pinned" ]; then
    echo "pass the uSockets the TLS repair was checked against"
else
    echo "FAIL uSockets changed under src/usockets_ssl.c: re-check the repair, then update the pin"
    fail=1
fi
# check-host.sh looks for the mark the repaired layer builds in.
mark=$(sed -n 's/^const char hollow_tls_read_repair\[\] = "\(.*\)";$/\1/p' ../src/usockets_ssl.c)
if [ -n "$mark" ] && grep -qxF "    tls_mark=\"$mark\"" ../deploy/check-host.sh; then
    echo "pass check-host.sh looks for the repaired TLS layer's mark"
else
    echo "FAIL check-host.sh and src/usockets_ssl.c name different TLS repair marks"
    fail=1
fi
# The handlers themselves: the real relay on loopback, driven over TLS.
bash ./run_live.sh "$out" || fail=1
# The same relay across a restart, the snapshot handed over through a stand-in fd store.
bash ./run_restart.sh "$out" || fail=1
[ -n "${RELAY_TESTS_KEEP:-}" ] || rm -rf "$out"
exit $fail
