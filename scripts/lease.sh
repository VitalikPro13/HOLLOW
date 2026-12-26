#!/usr/bin/env bash
# Shared test machines, leased first-come-first-served between parallel Claude
# sessions on this Mac (every remote machine is reached from here, so one
# local lock directory covers them all). A lease that outlives its holder is
# reclaimed, never killed: the job it named may still be running somewhere.
#
#   scripts/lease.sh run <resource> [--who NAME] [--wait SEC] [--slots N|half|all] [--heavy] [--tree DIR] -- <command...>
#   scripts/lease.sh acquire <resource> [--who NAME] [--ttl MIN] [--wait SEC] [--what TEXT] [--slots N|half|all] [--heavy] [--tree DIR]
#   scripts/lease.sh renew <resource> <lease-id> [--ttl MIN]
#   scripts/lease.sh release <resource> <lease-id>
#   scripts/lease.sh status
#   scripts/lease.sh pick rust [--suite|--heavy] [--unix] [--tree DIR] [--force]
#       prints pc-build or mac-build: the one with the most free capacity per
#       slot (why, on stderr). --suite = a full nextest suite, --heavy = a
#       mutation pass (both the PC, never the Mac), --unix = a unix-only crate
#       (never the PC), --tree = the job's worktree.
#
# `run` holds the lease for the command's life (bound to this process, no TTL)
# and exits with the command's code. `acquire` prints a lease id bound to a TTL
# (default 60 min) for jobs that outlive one shell; renew or release it.
# --slots takes several slots at once (half = half the machine, all = the whole
# machine); the queue stays first come, first served. `run` exports LEASE_SLOTS
# and LEASE_CAP.
#   scripts/lease.sh busy <resource>   exit 0 when any lease is held or queued
# A file ~/.hollow-leases/<resource>.hold puts a machine on hold: `pick` skips
# it and run/acquire refuse with the file's text unless --force. A hold whose
# text names `--is-ancestor <commit>` lets through, without --force, a --tree
# whose HEAD contains that commit.
# Exit codes: 3 = gave up waiting (--wait), 5 = on hold, 2 = usage.
# Bash 3.2 (macOS /bin/bash): no associative arrays, no mapfile.
set -u

LEASE_DIR="${HOLLOW_LEASE_DIR:-$HOME/.hollow-leases}"
MAC_MIN_FREE_GB=40 PC_MIN_FREE_GB=25

# Slots per resource; the build slots stop two teams compiling at once from
# starving the mini (cargo builds, nextest, flutter test, Xcode builds).
capacity_of() {
    case "$1" in
        mac-build) echo 2 ;;
        mac-ios-sims|mac-android|mac-desktop-app) echo 1 ;;
        # Targeted flutter tests and analyze, so a ten-second test never queues behind Rust.
        mac-light) echo 1 ;;
        # The PC idles otherwise: two Rust jobs at `-j 7` each leave it two threads.
        pc-build) echo 2 ;;
        pc-fleet|linux-vm|hollowsrv|vps-relay-tests) echo 1 ;;
        *) echo 0 ;;
    esac
}
KNOWN="mac-build mac-light mac-ios-sims mac-android mac-desktop-app pc-fleet pc-build linux-vm hollowsrv vps-relay-tests"

die() { echo "lease: $*" >&2; exit 2; }
now() { date +%s; }
field() { sed -n "s/^$2=//p" "$1" 2>/dev/null | head -n 1; }

# The start time pins a pid against reuse.
proc_start() { ps -o lstart= -p "$1" 2>/dev/null | tr -s ' '; }

alive() { # file -> 0 if its holder or waiter still counts
    local f="$1" pid pstart exp beat
    pid=$(field "$f" pid)
    if [ -n "$pid" ]; then
        pstart=$(field "$f" pstart)
        [ -n "$(proc_start "$pid")" ] && [ "$(proc_start "$pid")" = "$pstart" ]
        return
    fi
    exp=$(field "$f" expires)
    beat=$(field "$f" beat)
    if [ -n "$exp" ]; then [ "$exp" -gt "$(now)" ]; return; fi
    [ -n "$beat" ] && [ $(( $(now) - beat )) -lt 180 ]
}

MUTEX="$LEASE_DIR/.mutex"
lock() {
    local tries=0
    mkdir -p "$LEASE_DIR"
    until mkdir "$MUTEX" 2>/dev/null; do
        tries=$((tries + 1))
        # A holder dies between mkdir and rmdir only on a kill -9; 30 s is far past any critical section.
        if [ "$tries" -gt 300 ]; then rmdir "$MUTEX" 2>/dev/null; tries=0; fi
        sleep 0.1
    done
}
unlock() { rmdir "$MUTEX" 2>/dev/null; }

next_seq() {
    local f="$LEASE_DIR/.seq" n
    n=$(cat "$f" 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > "$f"
    printf '%012d' "$n"
}

reap() { # resource; caller holds the mutex
    local r="$1" f
    for f in "$LEASE_DIR/$r"/held/* "$LEASE_DIR/$r"/queue/*; do
        [ -f "$f" ] || continue
        if ! alive "$f"; then
            case "$f" in
                */held/*) echo "lease: reclaimed $r from $(field "$f" who) ($(field "$f" what)): holder gone or TTL passed; its job was NOT stopped" >&2 ;;
            esac
            rm -f "$f"
        fi
    done
}

# The commit a hold lets through for --tree, when its text names one.
hold_commit() { grep -oE -- '--is-ancestor +[0-9a-f]{7,40}' "$1" 2>/dev/null | head -n 1 | awk '{print $2}'; }
tree_passes_hold() { # resource tree -> 0 when the tree's HEAD contains the commit the hold names
    local c
    [ -n "${2:-}" ] || return 1
    c=$(hold_commit "$LEASE_DIR/$1.hold"); [ -n "$c" ] || return 1
    git -C "$2" merge-base --is-ancestor "$c" HEAD 2>/dev/null
}
on_hold() { # resource [tree] -> 0 when the hold applies to this job
    [ -f "$LEASE_DIR/$1.hold" ] || return 1
    ! tree_passes_hold "$1" "${2:-}"
}

hold_check() { # resource; refuses a held machine unless --force or a --tree the hold lets through
    local f="$LEASE_DIR/$1.hold"
    [ -f "$f" ] || return 0
    if tree_passes_hold "$1" "${TREE:-}"; then echo "lease: $1 is on hold; $TREE contains $(hold_commit "$f"), so it may run" >&2; return 0; fi
    [ "${FORCE:-0}" = 1 ] && { echo "lease: $1 is on hold, taken anyway (--force)" >&2; return 0; }
    echo "lease: $1 is ON HOLD: $(cat "$f")" >&2
    echo "lease: run 'bash scripts/lease.sh pick rust --tree <worktree>' for another machine (or --force if you must)" >&2
    exit 5
}

# mac-light is extra load beside the two build slots: it stands back while a fleet, a
# simulator or an emulator runs (they measure and make calls) and under 40% free memory.
light_must_wait() {
    local r f m
    [ -n "${HOLLOW_LIGHT_ANYWAY:-}" ] && return 1
    for r in mac-ios-sims mac-android mac-desktop-app; do
        for f in "$LEASE_DIR/$r"/held/*; do [ -f "$f" ] && alive "$f" && return 0; done
    done
    m=$(memory_pressure -Q 2>/dev/null | sed -n 's/.*free percentage: \([0-9]*\)%.*/\1/p')
    [ -n "$m" ] && [ "$m" -lt 40 ]
}
wait_for_light() { # wait in seconds, -1 = for ever
    local t0 said=0
    t0=$(now)
    while light_must_wait; do
        [ "$said" = 0 ] && echo "lease: mac-light stands back (a fleet or simulator runs, or memory is short)" >&2
        said=1
        if [ "$1" -ge 0 ] && [ $(( $(now) - t0 )) -ge "$1" ]; then echo "lease: gave up on mac-light after $1s" >&2; exit 3; fi
        sleep 5
    done
}

check_resource() {
    [ -n "${1:-}" ] || die "name a resource: $KNOWN"
    case " $KNOWN " in *" $1 "*) ;; *) die "unknown resource '$1'; known: $KNOWN" ;; esac
    [ "$(capacity_of "$1")" -gt 0 ] || die "'$1' has no slots now"
}

# Slots a held or queued file takes: its slots= field (1 when absent), "all" =
# the whole capacity, "half" = half of it, never more than the capacity, at least 1.
weight_of() { # file cap
    local w
    w=$(field "$1" slots); w=${w:-1}
    [ "$w" = all ] && w=$2
    [ "$w" = half ] && w=$(( $2 / 2 ))
    [ "$w" -gt "$2" ] 2>/dev/null && w=$2
    [ "$w" -lt 1 ] 2>/dev/null && w=1
    echo "$w"
}
slots_held() { # resource cap
    local f n=0
    for f in "$LEASE_DIR/$1"/held/*; do [ -f "$f" ] && n=$((n + $(weight_of "$f" "$2"))); done
    echo "$n"
}
slots_used() { # resource cap: held plus queued
    local f n
    n=$(slots_held "$1" "$2")
    for f in "$LEASE_DIR/$1"/queue/*; do [ -f "$f" ] && n=$((n + $(weight_of "$f" "$2"))); done
    echo "$n"
}
# acquire <resource> <who> <what> <wait> <pid> <pstart> <expires> [slots]; prints the lease id
do_acquire() {
    local r="$1" who="$2" what="$3" wait="$4" pid="$5" pstart="$6" expires="$7" want="${8:-1}"
    local cap ticket qf started held free rank t id last_note=0 ahead w ok tf
    mkdir -p "$LEASE_DIR/$r/held" "$LEASE_DIR/$r/queue"
    started=$(now)
    lock
    ticket=$(next_seq)
    qf="$LEASE_DIR/$r/queue/$ticket"
    printf 'who=%s\nwhat=%s\npid=%s\npstart=%s\nbeat=%s\nslots=%s\nqueued=%s\n' "$who" "$what" "$pid" "$pstart" "$(now)" "$want" "$(now)" > "$qf"
    unlock
    while :; do
        cap=$(capacity_of "$r")
        lock
        reap "$r"
        if [ ! -f "$qf" ]; then unlock; die "our queue ticket vanished"; fi
        cap=$(capacity_of "$r")
        held=$(slots_held "$r" "$cap")
        free=$((cap - held))
        rank=$(ls "$LEASE_DIR/$r/queue" | sort | grep -n "^$ticket\$" | cut -d: -f1)
        # Granted when the slots of every ticket ahead plus ours fit in what is free.
        ok=0; ahead=0
        if [ "$cap" -gt 0 ]; then
            for t in $(ls "$LEASE_DIR/$r/queue" | sort); do
                tf="$LEASE_DIR/$r/queue/$t"
                ahead=$((ahead + $(weight_of "$tf" "$cap")))
                if [ "$t" = "$ticket" ]; then [ "$ahead" -le "$free" ] && ok=1; break; fi
            done
        fi
        if [ "$ok" = 1 ]; then
            id="$ticket"
            w=$(weight_of "$qf" "$cap")
            printf 'who=%s\nwhat=%s\npid=%s\npstart=%s\nexpires=%s\nsince=%s\nslots=%s\n' \
                "$who" "$what" "$pid" "$pstart" "$expires" "$(now)" "$w" > "$LEASE_DIR/$r/held/$id"
            rm -f "$qf"
            unlock
            echo "$id"
            return 0
        fi
        # Waiters without a pid stay alive by heartbeat.
        sed -i '' "s/^beat=.*/beat=$(now)/" "$qf" 2>/dev/null || sed -i "s/^beat=.*/beat=$(now)/" "$qf"
        unlock
        t=$(now)
        if [ "$wait" -ge 0 ] && [ $((t - started)) -ge "$wait" ]; then
            lock; rm -f "$qf"; unlock
            echo "lease: gave up on $r after ${wait}s" >&2
            return 3
        fi
        if [ $((t - last_note)) -ge 60 ]; then
            echo "lease: waiting for $r ($(holders_line "$r"); place $rank in queue)" >&2
            last_note=$t
        fi
        sleep 2
    done
}

holders_line() {
    local r="$1" f out="" s
    for f in "$LEASE_DIR/$r"/held/*; do
        [ -f "$f" ] || continue
        s=$(field "$f" slots)
        out="$out${out:+, }$(field "$f" who)${s:+ [$s slot(s)]}: $(field "$f" what)"
    done
    echo "held by ${out:-nobody}"
}

parse_opts() { # sets WHO TTL WAIT WHAT SLOTSREQ FORCE HEAVY TREE; stops at --
    WHO="${HOLLOW_LEASE_WHO:-$(whoami)}"; TTL=60; WAIT=-1; WHAT=""; SLOTSREQ=1; FORCE=0; TREE=""
    REST=()
    while [ $# -gt 0 ]; do
        case "$1" in
            --who) WHO="$2"; shift 2 ;;
            --ttl) TTL="$2"; shift 2 ;;
            --wait) WAIT="$2"; shift 2 ;;
            --what) WHAT="$2"; shift 2 ;;
            --force) FORCE=1; shift ;;
            --heavy) shift ;; # older job scripts still pass it
            --tree) TREE="$2"; shift 2 ;;
            --slots) SLOTSREQ="$2"; shift 2
                case "$SLOTSREQ" in all|half|[1-9]|[1-9][0-9]) ;; *) die "--slots takes a number, half or all" ;; esac ;;
            --) shift; REST=("$@"); return ;;
            *) die "unknown option '$1'" ;;
        esac
    done
}

mac_free_gb() {
    if [ -n "${HOLLOW_MAC_FREE_GB:-}" ]; then echo "$HOLLOW_MAC_FREE_GB"; return; fi
    df -k "$HOME" 2>/dev/null | awk 'NR == 2 { print int($4 / 1048576) }'
}

# Free GB on the PC's D: (empty when the PC does not answer within a few seconds).
# A full D: failed builds with os error 112 twice on Nov 23 while pick kept choosing it.
pc_free_gb() {
    if [ -n "${HOLLOW_PC_FREE_GB:-}" ]; then echo "$HOLLOW_PC_FREE_GB"; return; fi
    # DriveInfo, not Get-PSDrive: over ssh Get-PSDrive reports 0 free.
    ssh -o ConnectTimeout=5 -o BatchMode=yes pc "powershell -NoProfile -Command \"[int]((New-Object System.IO.DriveInfo('D')).AvailableFreeSpace/1GB)\"" 2>/dev/null | tr -dc '0-9'
}

cmd_pick() {
    local kind="${1:-}" mode=normal unix=0 tree="" force=0 r c u note="" g cands rows best pcg=""
    [ "$kind" = rust ] || die "pick knows one kind: rust"
    shift
    while [ $# -gt 0 ]; do
        case "$1" in
            --suite|--heavy) mode=big; shift ;;
            --unix) unix=1; shift ;;
            --tree) tree="${2:-}"; shift 2 ;;
            --force) force=1; shift ;;
            *) die "pick rust takes --suite, --heavy, --unix, --tree DIR, --force" ;;
        esac
    done
    mkdir -p "$LEASE_DIR"
    cands="pc-build mac-build"
    [ "$mode" = normal ] || cands="pc-build"
    # The Mac is the only machine here that builds a unix-only crate.
    [ "$unix" = 1 ] && cands="mac-build"
    case " $cands " in *" pc-build "*) pcg=$(pc_free_gb) ;; esac
    lock
    rows=""
    for r in $cands; do
        if [ "$force" = 0 ] && on_hold "$r" "$tree"; then
            note="$note; $r on hold"
            if [ -n "$(hold_commit "$LEASE_DIR/$r.hold")" ]; then
                if [ -z "$tree" ]; then note="$note (pass --tree <worktree>: a tree containing $(hold_commit "$LEASE_DIR/$r.hold") may use it)"
                else note="$note ($tree lacks $(hold_commit "$LEASE_DIR/$r.hold"))"; fi
            fi
            continue
        fi
        if [ "$r" = mac-build ]; then
            g=$(mac_free_gb)
            if [ "${g:-0}" -lt "$MAC_MIN_FREE_GB" ] 2>/dev/null; then note="$note; mac-build skipped: the Mac has ${g:-?} GB free (< $MAC_MIN_FREE_GB)"; continue; fi
        fi
        if [ "$r" = pc-build ] && ! [ "${pcg:-0}" -ge "$PC_MIN_FREE_GB" ] 2>/dev/null; then
            note="$note; pc-build skipped: D: has ${pcg:-?} GB free (< $PC_MIN_FREE_GB)"; continue
        fi
        c=$(capacity_of "$r"); reap "$r" 2>/dev/null; u=$(slots_used "$r" "$c")
        rows="$rows$r $c $u
"
    done
    unlock
    # The smallest load per slot, queue included; the PC is listed first and wins ties.
    best=$(printf '%s' "$rows" | awk 'NF == 3 { l = $3 / $2; if (b == "" || l < bl) { b = $1; bl = l } } END { if (b != "") print b }')
    [ -n "$note" ] && echo "pick:${note#;}" >&2
    if [ -z "$best" ]; then echo "lease: pick found no machine (all on hold or out of disk)" >&2; exit 1; fi
    echo "$best"
}

cmd="${1:-}"; [ $# -gt 0 ] && shift
case "$cmd" in
    run)
        r="${1:-}"; check_resource "$r"; shift
        parse_opts "$@"
        hold_check "$r"
        [ ${#REST[@]} -gt 0 ] || die "run needs -- <command>"
        [ -n "$WHAT" ] || WHAT="${REST[*]}"
        [ "$r" = mac-light ] && wait_for_light "$WAIT"
        id=$(do_acquire "$r" "$WHO" "$WHAT" "$WAIT" "$$" "$(proc_start $$)" "" "$SLOTSREQ") || exit $?
        trap 'lock; rm -f "$LEASE_DIR/$r/held/$id"; unlock' EXIT
        # What the command was granted, so it can size its threads to its share.
        LEASE_SLOTS=$(field "$LEASE_DIR/$r/held/$id" slots); LEASE_CAP=$(capacity_of "$r")
        export LEASE_SLOTS="${LEASE_SLOTS:-1}" LEASE_CAP
        trap 'exit 130' INT TERM
        echo "lease: holding $r ($id)" >&2
        "${REST[@]}"
        exit $?
        ;;
    acquire)
        r="${1:-}"; check_resource "$r"; shift
        parse_opts "$@"
        hold_check "$r"
        do_acquire "$r" "$WHO" "${WHAT:-unnamed job}" "$WAIT" "" "" "$(( $(now) + TTL * 60 ))" "$SLOTSREQ"
        ;;
    renew)
        r="${1:-}"; id="${2:-}"; check_resource "$r"; [ -n "$id" ] || die "renew needs a lease id"
        shift 2; parse_opts "$@"
        lock
        f="$LEASE_DIR/$r/held/$id"
        if [ ! -f "$f" ]; then unlock; echo "lease: $r $id is not held (reclaimed?)" >&2; exit 1; fi
        sed -i '' "s/^expires=.*/expires=$(( $(now) + TTL * 60 ))/" "$f"
        unlock
        ;;
    release)
        r="${1:-}"; id="${2:-}"; check_resource "$r"; [ -n "$id" ] || die "release needs a lease id"
        lock
        rm -f "$LEASE_DIR/$r/held/$id"; unlock
        ;;
    busy)
        r="${1:-}"; check_resource "$r"
        lock; reap "$r" 2>/dev/null
        n=$(find "$LEASE_DIR/$r/held" "$LEASE_DIR/$r/queue" -type f 2>/dev/null | wc -l | tr -d ' ')
        unlock
        [ "$n" -gt 0 ]
        ;;
    pick)
        cmd_pick "$@"
        ;;
    status)
        mkdir -p "$LEASE_DIR"
        # Printed after unlock: a reader that quits early (| head, grep -q) must
        # not kill us while we hold the mutex.
        lock
        out=$(for r in $KNOWN; do
            reap "$r" 2>/dev/null
            printf '%-16s %s/%s  ' "$r" "$(slots_held "$r" "$(capacity_of "$r")")" "$(capacity_of "$r")"
            line=$(holders_line "$r")
            [ -f "$LEASE_DIR/$r.hold" ] && line="ON HOLD ($(head -c 80 "$LEASE_DIR/$r.hold")...); $line"
            q=$(ls "$LEASE_DIR/$r/queue" 2>/dev/null | sort | while read -r t; do printf '%s ' "$(field "$LEASE_DIR/$r/queue/$t" who)"; done)
            echo "$line${q:+; queue: $q}"
        done)
        unlock
        echo "$out"
        ;;
    *)
        sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
        exit 2
        ;;
esac
