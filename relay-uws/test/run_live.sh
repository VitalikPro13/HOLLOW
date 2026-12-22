#!/bin/bash
# Live tests of the relay's dispatch gates (test_relay_live.cpp): builds the real relay,
# runs it on 127.0.0.1 with a throwaway certificate and drives it over TLS.
# run_tests.sh calls it with its scratch directory; SANITIZE=1 builds the relay and the
# client with ASan and UBSan. Skips, saying why, when the vendored uWebSockets/uSockets
# sources or the openssl tool are missing.
#   bash run_live.sh [dir]
#   RELAY_LIVE_BUILD=<dir>    keep the relay's objects there between runs
#   RELAY_LIVE_PORTS=lo-hi    pick the relay's port in this range (a machine others share)
#   RELAY_LIVE_JOBS=n         compile at most n objects at once
#   RELAY_LIVE_VARIANTS="a b" run only these variants (main, push, fetch_fuzz, deny, exempt, backpressure,
#                             breaker_shadow, breaker_enforce, oom, batch, shadow_env, window,
#                             window_total, connected, cgnat, refuse, floor, people, license, license_unread,
#                             license_grace); "none" builds only
cd "$(dirname "$0")" || exit 1
# The carrier-NAT cases hold about 600 sockets on each side.
ulimit -n 8192 2> /dev/null || ulimit -n 4096 2> /dev/null || true

skip() {
    echo "skip test_relay_live ($1)"
    exit 0
}
[ -f ../uWebSockets/src/App.h ] && [ -f ../uSockets/src/libusockets.h ] ||
    skip "no uWebSockets/uSockets sources; git submodule update --init"
command -v openssl > /dev/null || skip "no openssl tool"
command -v gcc > /dev/null || skip "no gcc"

dir=${1:-$(mktemp -d)}/live
flags="-O1"
flavor=plain
if [ "${SANITIZE:-0}" = 1 ]; then
    flags="$flags -g -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer"
    flavor=sanitize
fi
obj=${RELAY_LIVE_BUILD:-$dir}/$flavor
mkdir -p "$dir" "$obj"

relay_pid=
trap '[ -n "$relay_pid" ] && kill -KILL "$relay_pid" 2> /dev/null' EXIT

build_fail() {
    echo "BUILD FAIL test_relay_live ($1)"
    head -30 "$2"
    exit 1
}

# Compiles in the background unless the object is newer than its source and every
# relay header. Each job's name keys its log.
pids=()
names=()
compile() {
    local name=$1 src=$2 out=$3
    shift 3
    local newest
    newest=$(ls -t "$src" ../src/*.h | head -1)
    if [ -f "$out" ] && [ "$out" -nt "$newest" ]; then return; fi
    while [ "${RELAY_LIVE_JOBS:-0}" -gt 0 ] && [ "$(jobs -rp | wc -l)" -ge "$RELAY_LIVE_JOBS" ]; do sleep 0.2; done
    "$@" -c "$src" -o "$out" > "$dir/$name.build" 2>&1 &
    pids+=($!)
    names+=("$name")
}
wait_all() {
    local i
    for i in "${!pids[@]}"; do
        if ! wait "${pids[$i]}"; then
            rm -f "$obj/${names[$i]}.o"
            build_fail "${names[$i]}" "$dir/${names[$i]}.build"
        fi
    done
    pids=()
    names=()
}

us_c="gcc -std=c11 $flags -DLIBUS_USE_OPENSSL -I../uSockets/src"
# A session grace of seconds, so the tests watch one run out. The connection limits are
# settings (conn_limits.h): run_variant gives each relay three sockets an address, so they
# fill one inside its burst of thirty new sockets (ten a minute after it).
relay_cxx="g++ -std=c++20 $flags -DLIBUS_USE_OPENSSL -DHOLLOW_RELAY_TEST_LOOPBACK=1 -DHOLLOW_RELAY_TEST_GRACE_SECS=5 -I../uWebSockets/src -I../uSockets/src -I../src"

objects=()
for f in bsd context loop socket eventing/epoll_kqueue eventing/gcd eventing/libuv; do
    name=us_${f//\//_}
    compile "$name" "../uSockets/src/$f.c" "$obj/$name.o" $us_c
    objects+=("$obj/$name.o")
done
# crypto/openssl.c as the relay builds it, repaired (src/usockets_ssl.c).
compile us_ssl ../src/usockets_ssl.c "$obj/us_ssl.o" $us_c
objects+=("$obj/us_ssl.o")
compile us_sni_tree ../uSockets/src/crypto/sni_tree.cpp "$obj/us_sni_tree.o" \
    g++ -std=c++20 $flags -DLIBUS_USE_OPENSSL -I../uSockets/src
objects+=("$obj/us_sni_tree.o")
for f in main crypto license reports http_handlers snapshot; do
    compile "$f" "../src/$f.cpp" "$obj/$f.o" $relay_cxx
    objects+=("$obj/$f.o")
done
# Whether a variant runs (RELAY_LIVE_VARIANTS, a mutation pass's subset; all by default).
wanted() { [ -z "${RELAY_LIVE_VARIANTS:-}" ] || [[ " $RELAY_LIVE_VARIANTS " == *" $1 "* ]]; }
compile ws_handler_main ../src/ws_handler.cpp "$obj/ws_handler_main.o" $relay_cxx
# The circuit breaker in shadow mode by default (breaker.h); the main build enforces, as
# every relay does unless its operator sets BREAKER_MODE=shadow.
shadow_built=0
if wanted breaker_shadow; then
    compile ws_handler_shadow ../src/ws_handler.cpp "$obj/ws_handler_shadow.o" $relay_cxx -DHOLLOW_BREAKER_ENFORCE=0
    shadow_built=1
fi
g++ -std=c++17 $flags -I../src test_relay_live.cpp ../src/crypto.cpp \
    -o "$dir/client" -lssl -lcrypto "${SODIUM_LIB:--lsodium}" > "$dir/client.build" 2>&1 &
pids+=($!)
names+=(client)
wait_all
for v in main shadow; do
    [ $v = shadow ] && [ $shadow_built = 0 ] && continue
    g++ $flags "${objects[@]}" "$obj/ws_handler_$v.o" -o "$dir/relay_$v" -lssl -lcrypto "${SODIUM_LIB:--lsodium}" -lz -pthread \
        > "$dir/link_$v.build" 2>&1 || build_fail "link $v" "$dir/link_$v.build"
done
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=relay.live.test \
    -keyout "$dir/key.pem" -out "$dir/cert.pem" > "$dir/cert.build" 2>&1 || build_fail certificate "$dir/cert.build"

domain=relay.live.test
fail=0
if [ "${SODIUM_LIB:-}" = -l:libsodium.a ]; then
    if readelf -d "$dir/relay_main" | grep -q 'libsodium'; then
        echo "FAIL the live relay links libsodium as a shared library"
        fail=1
    else
        echo "pass the live relay links libsodium in, as the release relay does"
    fi
fi
# The repaired TLS layer over real TLS sessions, on the relay's own uSockets objects.
us_objects=()
for f in bsd context loop socket eventing_epoll_kqueue eventing_gcd eventing_libuv sni_tree; do us_objects+=("$obj/us_$f.o"); done
if $us_c -c test_usockets_ssl.c -o "$dir/test_usockets_ssl.o" > "$dir/test_usockets_ssl.build" 2>&1 &&
    g++ $flags "$dir/test_usockets_ssl.o" "${us_objects[@]}" -o "$dir/test_usockets_ssl" -lssl -lcrypto \
        >> "$dir/test_usockets_ssl.build" 2>&1; then
    if timeout 60 "$dir/test_usockets_ssl" "$dir/cert.pem" "$dir/key.pem" > "$dir/test_usockets_ssl.log" 2>&1; then
        echo "pass test_usockets_ssl ($(grep -c '  ok' "$dir/test_usockets_ssl.log") checks)"
    else
        echo "FAIL test_usockets_ssl"
        grep -v '  ok' "$dir/test_usockets_ssl.log" | head -20
        fail=1
    fi
else
    build_fail test_usockets_ssl "$dir/test_usockets_ssl.build"
fi
# The measuring hooks (measure.h) leave no trace in a relay built without HOLLOW_RELAY_MEASURE:
# no line of any translation unit names them once preprocessed.
for f in main crypto license reports http_handlers snapshot ws_handler; do
    traces=$($relay_cxx -E "../src/$f.cpp" 2> "$dir/pp_$f.err" | grep -v '^#' | grep -cE 'measure::|namespace measure|g2-measure|MeasureClose|measure_[a-z]' || true)
    if [ ! -s "$dir/pp_$f.err" ] && [ "$traces" = 0 ]; then
        echo "  ok   a plain build of $f.cpp carries no measuring code"
    else
        echo "  FAIL a plain build of $f.cpp carries measuring code ($traces lines)"
        fail=1
    fi
done
# --check-denylist reads a file the way the relay does: counts for a good one, where it is
# wrong (never the entry) for a bad one, and an exit status for scripts.
printf '{"version":1,"servers":["3F2A0B1C2D3E4F5061728394A5B6C7D8E9F00112"],"identities":[],"networks":["2001:db8:1:2::9"]}' \
    > "$dir/deny_good.json"
printf '{"version":1,"servers":["3f2a0b1c2d3e4f5061728394a5b6c7d8e9f00112","12D3KooWNotAServerId"],"identities":[],"networks":[]}' \
    > "$dir/deny_bad.json"
good_out=$("$dir/relay_main" --check-denylist "$dir/deny_good.json" 2>&1)
good_rc=$?
bad_out=$("$dir/relay_main" --check-denylist "$dir/deny_bad.json" 2>&1)
bad_rc=$?
missing_out=$("$dir/relay_main" --check-denylist "$dir/deny_none.json" 2>&1)
missing_rc=$?
if [ $good_rc = 0 ] && [ "$good_out" = "ok: 1 servers, 0 identities, 1 networks" ] && [ $bad_rc = 1 ] &&
    grep -qF "servers, entry 2" <<<"$bad_out" && ! grep -qF "12D3KooWNotAServerId" <<<"$bad_out" &&
    [ $missing_rc = 1 ]; then
    echo "  ok   --check-denylist reads a file the way the relay does and names no entry"
else
    echo "  FAIL --check-denylist: good ($good_rc) $good_out / bad ($bad_rc) $bad_out / missing ($missing_rc) $missing_out"
    fail=1
fi
# A bare 32-hex server entry, the shape DM and own rooms share, reads but is warned of
# (review R7); a meeting id of that length is not.
printf '{"version":1,"servers":["0A1B2C3D4E5F60718293A4B5C6D7E8F9","conf:00112233445566778899aabbccddeeff","3f2a0b1c2d3e4f5061728394a5b6c7d8e9f00112"],"identities":[],"networks":[]}' \
    > "$dir/deny_legacy.json"
legacy_out=$("$dir/relay_main" --check-denylist "$dir/deny_legacy.json" 2>&1)
legacy_rc=$?
if [ $legacy_rc = 0 ] && [ "$(head -1 <<<"$legacy_out")" = "ok: 3 servers, 0 identities, 0 networks" ] &&
    grep -q "^warning: 1 server entry has 32 hexadecimal characters" <<<"$legacy_out" &&
    ! grep -qi "0a1b2c3d4e5f60718293a4b5c6d7e8f9" <<<"$legacy_out"; then
    echo "  ok   --check-denylist warns of a 32-hex server entry without naming it"
else
    echo "  FAIL --check-denylist legacy: ($legacy_rc) $legacy_out"
    fail=1
fi
# --check-keys (check-host.sh): only a keys file that is there but does not read fails, since
# the relay then refuses everyone (HOL-SEC-220); it prints counts, never a key.
printf '{"enabled":true,"keys":["CHECK-KEY-ONE","CHECK-KEY-TWO"]}' > "$dir/keys_good.json"
printf '{"enabled":true,"keys":["CHECK-KEY-ONE"' > "$dir/keys_bad.json"
kgood_out=$("$dir/relay_main" --check-keys "$dir/keys_good.json" 2>&1)
kgood_rc=$?
kbad_out=$("$dir/relay_main" --check-keys "$dir/keys_bad.json" 2>&1)
kbad_rc=$?
kmissing_out=$("$dir/relay_main" --check-keys "$dir/keys_none.json" 2>&1)
kmissing_rc=$?
if [ $kgood_rc = 0 ] && [ "$kgood_out" = "ok: members only, 2 key(s)" ] && [ $kbad_rc = 1 ] &&
    grep -q "^unreadable: " <<<"$kbad_out" && [ $kmissing_rc = 0 ] && grep -q "^missing: " <<<"$kmissing_out" &&
    ! grep -q "CHECK-KEY" <<<"$kgood_out$kbad_out"; then
    echo "  ok   --check-keys fails only a keys file that does not read, naming no key"
else
    echo "  FAIL --check-keys: good ($kgood_rc) $kgood_out / bad ($kbad_rc) $kbad_out / missing ($kmissing_rc) $kmissing_out"
    fail=1
fi
# A push port that is no port refuses the start, before any socket or file is touched.
port_refusals=0
for bad in 0 70000 abc " 3001" 3001x -1; do
    bad_port_out=$(HOLLOW_PUSH_PORT="$bad" timeout 10 "$dir/relay_main" --port 1 2>&1)
    [ $? = 2 ] && grep -qxF "[config] HOLLOW_PUSH_PORT must be a port number from 1 to 65535" <<<"$bad_port_out" &&
        port_refusals=$((port_refusals + 1))
done
if [ $port_refusals = 6 ]; then
    echo "  ok   a HOLLOW_PUSH_PORT that is no port refuses the start"
else
    echo "  FAIL a HOLLOW_PUSH_PORT that is no port started a relay ($port_refusals of 6 refused)"
    fail=1
fi
# Each relay posts wakes to a loopback port of its own (HOLLOW_PUSH_PORT), which the client
# holds (RELAY_LIVE_PUSH_PORT): no test relay ever posts to a real sidecar on 3001, and the
# live push cases always run.
free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])' 2> /dev/null ||
        echo $((33000 + RANDOM % 20000))
}
# A third argument is HOLLOW_CONN_RATE_EXEMPT for that run, which runs only the rate cases;
# a fourth the relay's send buffer in bytes, which runs only the dropped-write case; a fifth
# (shadow or enforce) scales the breaker down and runs only its cases; a sixth is the
# relay's send-buffer memory budget in bytes, which runs only the OOM-budget case.
run_variant() {
    local v=$1 name=${2:-$1} exempt=${3-} backpressure=${4-} breaker=${5-} budget=${6-} port tries=0 log=$dir/relay_${2:-$1}.log
    local extra=() args=() only=${RELAY_LIVE_ONLY-} stall= denylist=$dir/denylist_${2:-$1}.json mode=enforce
    local keys=$dir/no-keys.json client_timeout=240
    local push_port
    push_port=$(free_port)
    # Three sockets an address, ten new ones a minute after a burst of thirty; a carrier-NAT
    # relay keeps every default (512 an address, 120 a minute, the login windows).
    local limits=(CONN_LIMIT_IPV4=3 CONN_LIMIT_IPV6=3 CONN_RATE_IPV4=10 CONN_RATE_IPV6=10 HOLLOW_RELAY_TEST_CONN_BURST=30)
    [ "$v" = shadow ] && mode=shadow
    # Every case but the refuse and floor variants' joins the way apps before 0.14 did (no
    # pv:2) and names no version, so those relays admit every app; the refuse variant holds
    # the floor at 0.14 for its apps that name no version, the floor variant runs the default
    # (old_clients.h).
    local old_apps=(OLD_CLIENTS=admit)
    # Every relay starts with a valid empty denylist, the file the setup writes.
    printf '{"version":1,"servers":[],"identities":[],"networks":[]}\n' > "$denylist"
    if [ "$name" = deny ]; then
        only=deny
    elif [ "$name" = push ]; then
        # Its cases sit out real wake gaps: about 260 s under ASan on the Mac.
        only=push
        client_timeout=420
    elif [ "$name" = fetch_fuzz ]; then
        # A phone holds up to four sockets at once and logs in as often as the dice say.
        only=fetch_fuzz
        limits=(CONN_LIMIT_IPV4=64 CONN_RATE_IPV4=6000)
    elif [ "$name" = refuse ]; then
        only=refuse
        old_apps=(CLIENT_FLOOR=0.14)
        args=(--forwarder-peer-id 12D3KooWC4T1AXU2s2YBgGJ2FeaYVtsKoHZWJeubnWe9SnuSE7Zb)
    elif [ "$name" = floor ]; then
        only=floor
        old_apps=()
        args=(--forwarder-peer-id 12D3KooWC4T1AXU2s2YBgGJ2FeaYVtsKoHZWJeubnWe9SnuSE7Zb)
    elif [ "$name" = batch ]; then
        only=batch
    elif [ "$name" = window ]; then
        only=window
        limits+=(CONN_LIMIT_IPV4=64 LOGIN_WINDOW_PER_BLOCK=8 LOGIN_WINDOW_TOTAL=24)
    elif [ "$name" = window_total ]; then
        only=window_total
        limits=(CONN_LIMIT_IPV4=4096 CONN_RATE_IPV4=6000 LOGIN_WINDOW_PER_BLOCK=500 LOGIN_WINDOW_TOTAL=500)
    elif [ "$name" = connected ]; then
        only=connected
        limits+=(CONN_LIMIT_IPV4=64 CONNECTED_LIMIT=12)
    elif [ "$name" = people ]; then
        # The forwarder BRK_FORWARDER_SEED derives, so the count can leave it out.
        only=people
        args=(--forwarder-peer-id 12D3KooWC4T1AXU2s2YBgGJ2FeaYVtsKoHZWJeubnWe9SnuSE7Zb)
    elif [ "$name" = cgnat ]; then
        only=cgnat
        limits=(CONN_RATE_IPV4=6000)
    elif [ "$name" = license ]; then
        # A members-only relay (#153): the keys test_relay_live.cpp's LICENSE_KEYS names, the
        # breaker scaled down as for breaker_enforce so a device can be paused.
        only=license
        keys=$dir/keys_license.json
        printf '{"enabled":true,"keys":["LIVE-SEAT-IPLIMIT","LIVE-SEAT-COOLDOWN","LIVE-SEAT-SUPERSEDE","LIVE-SEAT-PATHS","LIVE-SEAT-REVOKE"]}\n' > "$keys"
        extra=(HOLLOW_RELAY_TEST_BREAKER_W=100 HOLLOW_RELAY_TEST_BREAKER_T=60)
        # Three keys.json reloads, each up to 30 s apart.
        client_timeout=420
    elif [ "$name" = license_grace ]; then
        # Graces of two minutes outlive a keys.json reload; room for the logins that watch
        # for each reload.
        only=license_grace
        keys=$dir/keys_grace.json
        printf '{"enabled":true,"keys":["LIVE-GRACE-A","LIVE-GRACE-B"]}\n' > "$keys"
        limits=(CONN_LIMIT_IPV4=64 CONN_RATE_IPV4=6000)
        extra=(HOLLOW_RELAY_TEST_GRACE=120)
        client_timeout=300
    elif [ "$name" = license_unread ]; then
        # A members-only relay whose keys.json does not read at boot (HOL-SEC-220).
        only=license_unread
        keys=$dir/keys_unread.json
        printf '{"enabled":true,"keys":["LIVE-UNREAD"' > "$keys"
    elif [ "$name" = shadow_env ]; then
        # An operator's BREAKER_MODE=shadow on a relay built to enforce.
        only=batch
        limits+=(BREAKER_MODE=shadow)
        mode=shadow
    elif [ -n "$breaker" ]; then
        # Budgets / 100 and times / 60: the numbers test_relay_live.cpp's BRK_W and BRK_T name.
        extra=(HOLLOW_RELAY_TEST_BREAKER_W=100 HOLLOW_RELAY_TEST_BREAKER_T=60)
        args=(--forwarder-peer-id 12D3KooWC4T1AXU2s2YBgGJ2FeaYVtsKoHZWJeubnWe9SnuSE7Zb)
        only=breaker_$breaker
    elif [ -n "$exempt" ]; then
        extra=(HOLLOW_CONN_RATE_EXEMPT="$exempt")
        only=rate_exempt
    elif [ -n "$backpressure" ]; then
        extra=(HOLLOW_RELAY_TEST_BACKPRESSURE="$backpressure")
        only=dropped_write
    elif [ -n "$budget" ]; then
        # A short stall window so the test watches a non-reading receiver get closed.
        stall=5000
        extra=(HOLLOW_RELAY_TEST_SEND_BUDGET="$budget" HOLLOW_RELAY_TEST_STALL_MS=$stall)
        only=oom
    fi
    while :; do
        if [ -n "$RELAY_LIVE_PORTS" ]; then
            port=$((${RELAY_LIVE_PORTS%-*} + RANDOM % (${RELAY_LIVE_PORTS#*-} - ${RELAY_LIVE_PORTS%-*} + 1)))
        else
            port=$((20000 + RANDOM % 12000))
        fi
        # Never under a systemd fd store, never near the real push sidecar's token.
        env -u NOTIFY_SOCKET -u LISTEN_PID -u LISTEN_FDS -u LISTEN_FDNAMES -u HOLLOW_PUSH_TOKEN \
            -u HOLLOW_CONN_RATE_EXEMPT -u HOLLOW_RELAY_TEST_BACKPRESSURE -u HOLLOW_RELAY_TEST_BREAKER_W \
            -u HOLLOW_RELAY_TEST_BREAKER_T -u HOLLOW_RELAY_TEST_SEND_BUDGET -u HOLLOW_RELAY_TEST_STALL_MS \
            -u CONN_LIMIT_IPV4 -u CONN_LIMIT_IPV6 -u CONN_RATE_IPV4 -u CONN_RATE_IPV6 -u LOGIN_WINDOW_PER_BLOCK \
            -u LOGIN_WINDOW_TOTAL -u CONNECTED_LIMIT -u BREAKER_MODE -u HOLLOW_RELAY_TEST_CONN_BURST -u OLD_CLIENTS -u CLIENT_FLOOR \
            "${old_apps[@]}" "${limits[@]}" "${extra[@]}" TURN_SECRET=live-test HOLLOW_PUSH_PORT="$push_port" "$dir/relay_$v" "${args[@]}" --port "$port" --domain "$domain" \
            --cert-file "$dir/cert.pem" --key-file "$dir/key.pem" \
            --keys-file "$keys" --reports-file "$dir/reports_$name.json" \
            --denylist-file "$denylist" > "$log" 2>&1 &
        relay_pid=$!
        for _ in $(seq 100); do
            grep -q "Listening on port" "$log" && break
            kill -0 "$relay_pid" 2> /dev/null || break
            sleep 0.1
        done
        grep -q "Listening on port" "$log" && break
        kill -KILL "$relay_pid" 2> /dev/null
        wait "$relay_pid" 2> /dev/null
        relay_pid=
        tries=$((tries + 1))
        if [ $tries -ge 5 ]; then
            echo "FAIL test_relay_live/$name (the relay never listened)"
            tail -20 "$log"
            fail=1
            return
        fi
    done

    # The client's last case sends the relay SIGTERM itself (the drain hint); its pid
    # also lets a probe read the relay's memory. Under ASan the run takes about 96 s.
    RELAY_LIVE_DENYLIST=$denylist RELAY_LIVE_KEYS=$keys RELAY_LIVE_BREAKER_MODE=$mode \
    RELAY_LIVE_PUSH_PORT=$push_port RELAY_LIVE_ONLY=$only RELAY_LIVE_BACKPRESSURE=$backpressure RELAY_LIVE_SEND_BUDGET=$budget RELAY_LIVE_STALL_MS=$stall RELAY_LIVE_SANITIZED=${SANITIZE:-0} RELAY_LIVE_PID=$relay_pid timeout "$client_timeout" "$dir/client" "$port" "$domain" \
        > "$dir/client_$name.log" 2>&1
    local rc=$?
    # A relay that does not exit on SIGTERM is down until systemd kills it.
    kill -TERM "$relay_pid" 2> /dev/null
    local exited=0
    for _ in $(seq 100); do
        if ! kill -0 "$relay_pid" 2> /dev/null; then
            exited=1
            break
        fi
        sleep 0.1
    done
    [ $exited = 1 ] || kill -KILL "$relay_pid" 2> /dev/null
    wait "$relay_pid"
    local relay_rc=$?
    relay_pid=

    # The list is announced by its counts alone, and only when it is set.
    local said=ok
    if [ -n "$exempt" ]; then
        grep -qxF "[config] New-connection rate exemption: 1 address block(s), 3 entry(s) ignored" "$log" ||
            said="no count line"
        ! grep -qF "127.0.241" "$log" || said="the log names an address"
    elif grep -qF "rate exemption" "$log"; then
        said="an exemption line without a list"
    fi
    # The denylist is announced by its counts alone: no server id, identity or address.
    grep -qF "[deny] loaded: 0 servers, 0 identities, 0 networks" "$log" || said="no denylist count line"
    grep -qxF "[config] Push sidecar port: $push_port" "$log" || said="the relay did not take HOLLOW_PUSH_PORT"
    if grep -E '^\[deny\]' "$log" | grep -qE '[0-9a-f]{32}|12D3KooW|127\.0\.[0-9]+\.[0-9]+'; then
        said="a denylist line names an entry"
    fi
    # The operator's refusal lines (#153): each kind said, at most once a minute, and by
    # counts alone: no peer id, address or key.
    if [ "$name" = license ]; then
        grep -q '^\[license\] [0-9]* login(s) refused since the last line like this: every device seat' "$log" ||
            said="no full-key line"
        grep -q '^\[breaker\] [0-9]* login(s) refused since the last line like this: the device was paused' "$log" ||
            said="no cooldown line"
        grep -q '^\[limits\] [0-9]* connection(s) refused since the last line like this' "$log" || said="no ip_limit line"
        [ "$(grep -c '^\[license\] [0-9]* login(s) refused' "$log")" -le 3 ] || said="full-key lines past once a minute"
        if grep -E '^\[(license|breaker|limits)\]' "$log" | grep -qE '12D3KooW|127\.0\.[0-9]+\.[0-9]+|LIVE-SEAT'; then
            said="a refusal line names a device, an address or a key"
        fi
    fi
    if [ "$name" = license_unread ]; then
        grep -q '^\[license\] .* is there but does not read: every login is refused until it does' "$log" ||
            said="no line that keys.json does not read"
        ! grep -q 'license system disabled' "$log" || said="it said the license system is off"
        ! grep -q 'LIVE-UNREAD' "$log" || said="a line names a key"
    fi
    local checks
    checks=$(grep -c '  ok' "$dir/client_$name.log")
    if [ $rc = 0 ] && [ $exited = 1 ] && [ $relay_rc = 0 ] && [ "$said" = ok ] &&
        ! grep -qE "AddressSanitizer|LeakSanitizer|runtime error:" "$log"; then
        echo "pass test_relay_live/$name ($checks checks)"
        return
    fi
    if [ $rc = 124 ]; then
        echo "FAIL test_relay_live/$name (hung, killed after $client_timeout s)"
    elif [ $exited = 0 ]; then
        echo "FAIL test_relay_live/$name (the relay ignored SIGTERM)"
    elif [ "$said" != ok ]; then
        echo "FAIL test_relay_live/$name (startup log: $said)"
    else
        echo "FAIL test_relay_live/$name (client $rc, relay $relay_rc)"
    fi
    grep -E '^ *FAIL' "$dir/client_$name.log" | head -20
    grep -v '  ok' "$dir/client_$name.log" | head -30
    grep -E -A12 "AddressSanitizer|LeakSanitizer|runtime error:" "$log" | head -40
    fail=1
}

wanted main && run_variant main
# The push pacing cases sit out real gaps, two minutes in all: a relay and a run of their own.
wanted push && run_variant main push
# Random lives of push fetches beside the app: a fixed seed, about forty seconds.
wanted fetch_fuzz && run_variant main fetch_fuzz
# The operator denylist against a relay of its own: the client rewrites its file.
wanted deny && run_variant main deny
# Apps before 0.14 against a relay that refuses them, as every relay does by default.
wanted refuse && run_variant main refuse
# Apps that name their version against the default client floor (0.15).
wanted floor && run_variant main floor
# The exemption list: a v4 address written v4-mapped, beside three entries it ignores.
wanted exempt && run_variant main exempt "::ffff:127.0.241.3, not-an-address,127.0.241, 0.0.0.0"
# A 1 MiB send buffer: a test drains it and writes again inside one session tick.
wanted backpressure && run_variant main backpressure "" 1048576
# The circuit breaker scaled down: enforced (every relay's default), then in shadow mode.
wanted breaker_shadow && run_variant shadow breaker_shadow "" "" shadow
wanted breaker_enforce && run_variant main breaker_enforce "" "" enforce
# The 0.14 relay track: batched presence and the short answer, an operator's shadow switch,
# the pre-login window, the connected budget, and 300 users behind one carrier NAT.
wanted batch && run_variant main batch
wanted shadow_env && run_variant main shadow_env
wanted window && run_variant main window
wanted window_total && run_variant main window_total
wanted connected && run_variant main connected
wanted cgnat && run_variant main cgnat
# Who /server-stats counts online: identities on screen, never the forwarder (#150).
wanted people && run_variant main people
# Access-key seats on a members-only relay: every refusal and close gives its seat back (#153).
wanted license && run_variant main license
# A keys.json that does not read at boot shuts the relay until it does (HOL-SEC-220).
wanted license_unread && run_variant main license_unread
# Sessions in grace across keys.json reloads: a dropped key or a gate turned on ends them.
wanted license_grace && run_variant main license_grace
# A 32 MiB send-buffer memory budget and a 5 s stall window: honest traffic passes, effects stay bounded.
wanted oom && run_variant main oom "" "" "" 33554432
exit $fail
