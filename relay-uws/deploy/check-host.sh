#!/bin/bash
# Checks a relay host against what harden-host.sh and the unit files promise:
# the services run as accounts that cannot become root, no secret or private
# key is readable by other local accounts, every service sits in a sandbox,
# and nothing of theirs lands on the disk. Prints one line per check and exits
# 1 if any fails. Changes nothing. Units under other names can be added as
# arguments.
#
#   sudo bash deploy/check-host.sh [unit ...]
set -u

if [ "$(id -u)" != "0" ]; then
    echo "Run it with sudo: it reads unit settings and file permissions only root can see." >&2
    exit 2
fi

fail=0
ok()  { echo "  ok    $1"; }
bad() { echo "  FAIL  $1"; fail=1; }

units=()
for u in hollow-relay hollow-push hollow-forwarder hollow-coturn coturn hollow-duckdns hollow-cake "$@"; do
    [ "$(systemctl show -p LoadState --value "$u" 2>/dev/null)" = loaded ] && units+=("$u")
done
if [ ${#units[@]} -eq 0 ]; then
    echo "No relay services found under systemd (a Docker setup is checked by its compose file)."
fi

# Linux Mint's own sudoers.d files let EVERY account run these as root without a password
# (mintupdate 5.8.8.1 on Mint 21 and 6.1.5.1 on Mint 22: /etc/sudoers.d/mintupdate;
# mintdrivers 1.8.1 on Mint 22: /etc/sudoers.d/mintdrivers). Each one's source was read, and
# none runs a command its caller names: mint-refresh-cache updates APT's lists, or with
# --use-synaptic <window id> starts synaptic with fixed flags; dpkg_lock_check.sh runs fuser
# on dpkg's lock; synaptic-workaround.py takes only enable|disable and renames root's
# synaptic.conf; mintdrivers-remove-live-media unmounts /media/mintdrivers and drops its APT
# source; mintdrivers-load-broadcom-modules swaps the Broadcom wireless modules. They pass
# only for a unit with NoNewPrivileges=yes, under which sudo cannot raise the service at all.
MINT_SUDO_TOOLS="/usr/bin/mint-refresh-cache /usr/lib/linuxmint/mintUpdate/dpkg_lock_check.sh
/usr/lib/linuxmint/mintUpdate/synaptic-workaround.py /usr/bin/mintdrivers-remove-live-media
/usr/bin/mintdrivers-load-broadcom-modules"

# sudo_rules <`sudo -l -U` output>: the account's rules, one per line, as sudo shows them.
sudo_rules() { sed -n '/ may run the following commands/,$p' <<<"$1" | sed '1d;s/^[[:space:]]*//;/^$/d'; }

# mint_tool_rule <rule>: true for exactly "(root) NOPASSWD: <one of Mint's tools>".
mint_tool_rule() {
    local t
    for t in $MINT_SUDO_TOOLS; do [ "$1" = "(root) NOPASSWD: $t" ] && return 0; done
    return 1
}

# sudo_entry_files <`sudo -ll -U` output> <all|other>: the sudoers files sudo names for the
# account's rules, every one or only those of rules that are not exactly one of Mint's tools.
# "?" stands for a rule whose file this sudo does not name (1.9.9 names none), and for any
# line after the header outside an entry (an LDAP or SSSD role, a format this does not know).
sudo_entry_files() {
    awk -v tools="$MINT_SUDO_TOOLS" -v which="$2" '
    BEGIN { n = split(tools, t, /[ \n]+/); for (i = 1; i <= n; i++) if (t[i] != "") tool[t[i]] = 1 }
    # Mint-shaped: run as root, no password, one or more of the tools, and nothing else.
    function flush() {
        if (inentry && (which == "all" || !mint || !ncmd || !runas || !nopw)) print (file == "" ? "?" : file)
    }
    / may run the following commands/ && !inentry { header = 1; next }
    /^Sudoers entry:/ { flush(); inentry = 1; file = $0; sub(/^Sudoers entry:[ \t]*/, "", file)
                        mint = 1; ncmd = 0; incmd = 0; runas = 0; nopw = 0; next }
    /^[ \t]*$/ { next }
    !inentry { if (header) odd = 1; next }
    incmd && /^\t/ { c = $0; sub(/^\t+/, "", c); ncmd++; if (!(c in tool)) mint = 0; next }
    /^    RunAsUsers: / { incmd = 0; if ($0 == "    RunAsUsers: root") runas = 1; else mint = 0; next }
    /^    Options: / { incmd = 0; if ($0 == "    Options: !authenticate") nopw = 1; else mint = 0; next }
    /^    Commands:$/ { incmd = 1; next }
    { mint = 0; incmd = 0 }
    END { flush(); if (odd || !header) print "?" }' <<<"$1" | sort -u
}

# sudoers_files <etc dir>: the files sudo reads, /etc/sudoers and sudoers.d but the names
# it skips (a dot or a trailing ~).
sudoers_files() {
    local f
    echo "$1/sudoers"
    for f in "$1"/sudoers.d/*; do
        case ${f##*/} in *.* | *~) continue ;; esac
        if [ -f "$f" ]; then echo "$f"; fi
    done
}

# sudoers_files_for <account> <all|other>: the sudoers files with a rule whose user list
# names the account, one of its groups or ALL (for a sudo that does not say where a rule
# came from); with "other", a line that is exactly one of Mint's tools does not count.
sudoers_files_for() {
    local who g etc=${SUDOERS_ETC:-/etc} files
    who=" ALL $1 #$(id -u "$1" 2>/dev/null) "
    for g in $(id -nG "$1" 2>/dev/null); do who="$who%$g "; done
    for g in $(id -G "$1" 2>/dev/null); do who="$who%#$g "; done
    mapfile -t files < <(sudoers_files "$etc")
    awk -v who="$who" -v tools="$MINT_SUDO_TOOLS" -v which="$2" '
    BEGIN { n = split(tools, t, /[ \n]+/)
            for (i = 1; i <= n; i++) if (t[i] != "") { mint["ALL=NOPASSWD:" t[i]] = 1; mint["ALL=(root)NOPASSWD:" t[i]] = 1 } }
    FNR == 1 { cont = 0 }
    { buf = cont ? buf $0 : $0 }
    /\\$/ { sub(/\\$/, "", buf); cont = 1; next }
    { cont = 0; l = buf; sub(/^[ \t]+/, "", l)
      if (l == "" || l ~ /^#($|[^0-9])/ || l ~ /^(Defaults|[A-Za-z]+_Alias|@include)/) next
      split(l, f, /[ \t]+/); rest = substr(l, length(f[1]) + 1); gsub(/[ \t]/, "", rest)
      if (which == "other" && (rest in mint)) next
      n = split(f[1], u, ",")
      for (i = 1; i <= n; i++) if (u[i] != "" && index(who, " " u[i] " ")) { print FILENAME; break } }
    ' "${files[@]}" 2>/dev/null | sort -u
}

# risky_default <item>: true for a sudo default that changes what an allowed command runs:
# the environment it keeps or reads, the PATH its own commands search, its root or directory.
risky_default() {
    local v=${1//\\/} stock
    case "$v" in
    setenv | '!env_reset' | '!secure_path' | env_keep* | env_check* | env_file* | restricted_env_file* | \
        runchroot* | runcwd*) return 0 ;;
    secure_path=*)
        v=${v#secure_path=}
        v=${v//\"/}
        for stock in /usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/snap/bin \
            /usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin; do
            [ "$v" = "$stock" ] && return 1
        done
        return 0 ;;
    esac
    return 1
}

# risky_defaults <`sudo -l -U` output>: "<item><tab><file>" for each risky default that
# applies to the account. sudo lists the ones that match it; sudo-rs lists none, so then
# every Defaults line in the sudoers files counts. The file is a guess for sudo's list.
risky_defaults() {
    local etc=${SUDOERS_ETC:-/etc} items item f line files
    mapfile -t files < <(sudoers_files "$etc")
    if grep -q '^Matching Defaults entries for ' <<<"$1"; then
        items=$(sed -n '/^Matching Defaults entries for /,/^$/p' <<<"$1" | sed '1d;/^$/d' | tr '\n' ' ')
        while read -r item; do
            if [ -z "$item" ] || ! risky_default "$item"; then continue; fi
            f=$(grep -lE "^[[:space:]]*Defaults.*${item%%[=+-]*}" "${files[@]}" 2>/dev/null | paste -sd' ' -)
            printf '%s\t%s\n' "$item" "${f:-a sudoers file}"
        done < <(sed 's/,[[:space:]]*/\n/g;s/^[[:space:]]*//;s/[[:space:]]*$//' <<<"$items")
    else
        for f in "${files[@]}"; do
            while read -r line; do
                line=${line#Defaults}
                line=${line#*[[:space:]]}
                while read -r item; do
                    if [ -n "$item" ] && risky_default "$item"; then printf '%s\t%s\n' "$item" "$f"; fi
                done < <(sed 's/,[[:space:]]*/\n/g;s/^[[:space:]]*//;s/[[:space:]]*$//' <<<"$line")
            done < <(grep -E '^[[:space:]]*Defaults' "$f" 2>/dev/null | sed 's/^[[:space:]]*//')
        done
    fi
}

# account_writes <account> <path>: true when the account may change the path, or create it
# in the nearest directory that exists.
account_writes() {
    local p=$2
    while [ ! -e "$p" ] && [ "$p" != / ]; do p=${p%/*}; p=${p:-/}; done
    sudo -u "$1" test -w "$p" 2>/dev/null
}

# sudo_verdict <unit> <account> <unit's NoNewPrivileges> <`sudo -l -U` output> <`sudo -ll -U` output>:
# nothing when the account has no sudo rule, "mint <tools>" when every rule is one of Mint's
# tools under NoNewPrivileges, "unknown <line>" for an answer it cannot read, else
# "bad <the rules, the files they sit in, and why>".
sudo_verdict() {
    local unit=$1 user=$2 nnp=$3 rules others files r which=other defaults="" writes="" t first
    if ! grep -q ' may run the following commands' <<<"$4"; then
        grep -q ' is not allowed to run sudo' <<<"$4" && return 0
        # requiretty, a broken sudoers, an unknown sudo: nothing says the account cannot.
        first=$(sed -n '/[^[:space:]]/{p;q;}' <<<"$4")
        echo "unknown ${first:-no output}"
        return 0
    fi
    rules=$(sudo_rules "$4")
    [ "$nnp" = yes ] || which=all
    others=$(while read -r r; do
        if [ -n "$r" ] && { [ "$which" = all ] || ! mint_tool_rule "$r"; }; then echo "$r"; fi
    done <<<"$rules")
    # Defaults tied to one command (env_keep and the like) change what a tool does.
    if grep -q "Command-specific defaults" <<<"$4"; then others="${others:-$rules}"; fi
    # Both of sudo's views must agree: the long one shows each rule's run-as and options whole.
    grep -q '^Sudoers entry:' <<<"$5" || others="${others:-$rules}"
    defaults=$(risky_defaults "$4")
    for t in $MINT_SUDO_TOOLS; do
        grep -qxF "(root) NOPASSWD: $t" <<<"$rules" || continue
        if account_writes "$user" "$t"; then
            writes="$writes${writes:+, }$t"
        elif [[ ", $writes, " != *", ${t%/*}, "* ]] && account_writes "$user" "${t%/*}"; then
            writes="$writes${writes:+, }${t%/*}"
        fi
    done
    files=$(sudo_entry_files "$5" "$which")
    if [ -z "$others" ] && [ -z "$files" ] && [ -z "$defaults" ] && [ -z "$writes" ] && [ -n "$rules" ]; then
        echo "mint $(sort -u <<<"${rules//(root) NOPASSWD: /}" | grep -c .)"
        return 0
    fi
    [ -n "$others" ] || others=$rules
    if [ -z "$files" ] || grep -qx '?' <<<"$files"; then
        files=$( { grep -vx '?' <<<"$files"; sudoers_files_for "$user" "$which"; } | sed '/^$/d' | sort -u)
    fi
    printf 'bad %s (%s)' "$(paste -sd';' - <<<"$others" | sed 's/;/; /g')" \
        "$(if [ -n "$files" ]; then echo "in $(paste -sd' ' - <<<"$files")"; else echo "sudo -ll -U $user shows where"; fi)"
    if [ -n "$defaults" ]; then
        printf ', under the sudo defaults %s, which change what those commands run' \
            "$(awk -F'\t' '{ printf "%s%s (in %s)", (NR > 1 ? ", " : ""), $1, $2 }' <<<"$defaults")"
    fi
    if [ -n "$writes" ]; then printf ', and %s can change %s, so it could replace a tool sudo runs as root' "$user" "$writes"; fi
    if [ "$nnp" != yes ]; then printf ', and %s does not set NoNewPrivileges=yes, which would keep sudo from raising it' "$unit"; fi
    echo
}

# The programs the services start find every library they link to: a release
# upgrade can take away one the ready-made programs were built for (#153).
if [[ " ${units[*]} " == *" hollow-relay "* ]] || [[ " ${units[*]} " == *" hollow-forwarder "* ]]; then
    echo "Programs"
    for u in hollow-relay hollow-forwarder; do
        [[ " ${units[*]} " == *" $u "* ]] || continue
        exe=$(systemctl show -p ExecStart --value "$u" | sed -n 's/.*path=\([^ ;]*\).*/\1/p' | head -n 1)
        if [ -z "$exe" ] || [ ! -f "$exe" ]; then
            bad "$u starts ${exe:-no program}, which is not there"
            continue
        fi
        # ldd lists the libraries; nothing of the program runs.
        missing=$(LC_ALL=C ldd "$exe" 2>/dev/null | sed -n 's/^[[:space:]]*\([^[:space:]]*\) => not found.*/\1/p' |
            LC_ALL=C sort -u | paste -sd' ' -)
        if [ -n "$missing" ]; then
            bad "$u cannot start, because $exe needs $missing, which this system does not have. To build the programs here, run the setup from your copy of the repository (sudo bash relay-uws/install.sh) and choose Rebuild from this copy"
        else
            ok "$u's program $exe finds every library it needs"
        fi
    done
fi

echo "Service accounts"
for u in "${units[@]}"; do
    user=$(systemctl show -p User --value "$u")
    verdict=""
    # Without sudo nobody can use it, nor an account that does not exist now (a DynamicUser
    # unit that is not running). sudo's messages are translated, so they are read in English,
    # its errors too (requiretty answers with one).
    if [ -n "$user" ] && [ "$user" != root ] && command -v sudo >/dev/null 2>&1 && id -u "$user" >/dev/null 2>&1; then
        verdict=$(sudo_verdict "$u" "$user" "$(systemctl show -p NoNewPrivileges --value "$u")" \
            "$(LC_ALL=C sudo -l -U "$user" 2>&1)" "$(LC_ALL=C sudo -ll -U "$user" 2>/dev/null)")
    fi
    if [ -z "$user" ] || [ "$user" = root ]; then
        bad "$u runs as root"
    elif [ "${verdict%% *}" = bad ]; then
        bad "$u runs as $user, who may use sudo: ${verdict#bad }"
    elif [ "${verdict%% *}" = unknown ]; then
        bad "$u runs as $user, and sudo -l -U $user gave no answer this check can read (${verdict#unknown }), so it cannot tell whether $user may use sudo"
    elif id -nG "$user" 2>/dev/null | grep -qwE "sudo|admin|wheel|adm|docker|lxd"; then
        bad "$u runs as $user, a member of $(id -nG "$user")"
    elif [ "${verdict%% *}" = mint ]; then
        ok "$u runs as $user, which cannot become root. Linux Mint lets every account run ${verdict#mint } of its own maintenance tools with sudo, which this service's sandbox (NoNewPrivileges) blocks"
    else
        ok "$u runs as $user, which cannot become root"
    fi
    exe=$(systemctl show -p ExecStart --value "$u" | sed -n 's/.*path=\([^ ;]*\).*/\1/p' | head -n 1)
    if [ -n "$exe" ] && [ -n "$user" ] && [ "$user" != root ] && sudo -u "$user" test -w "$exe" 2>/dev/null; then
        bad "$u can rewrite its own program $exe"
    fi
done

# The accounts install.sh makes: none may log in or hold a password.
echo "Accounts"
for a in hollow-relay hollow-push hollow-fwd hollow-turn hollow-ddns hollow-build; do
    entry=$(getent passwd "$a") || continue
    shell=${entry##*:}
    pw=$(getent shadow "$a" | cut -d: -f2)
    case "$shell" in
    */nologin|*/false) ;;
    *) bad "the account $a has the login shell $shell"; continue ;;
    esac
    case "$pw" in
    '!'*|'*'*) ok "the account $a cannot log in and has no password" ;;
    *) bad "the account $a has a password set" ;;
    esac
done

echo "Secrets"
for u in "${units[@]}"; do
    if systemctl show -p Environment --value "$u" | grep -qE '(SECRET|TOKEN|PASSWORD|PRIVATE|LICENSE|CONN_RATE_EXEMPT)[A-Z_]*='; then
        bad "$u has a secret in Environment=, which any local account reads with systemctl show"
    else
        ok "$u keeps its secrets out of Environment="
    fi
    for f in $(systemctl show -p EnvironmentFiles --value "$u" | grep -oE '/[^ ]+'); do
        [ -e "$f" ] || continue
        mode=$(stat -c %a "$f")
        if [ "$(stat -c %U "$f")" != root ] || [ "${mode: -2}" != 00 ]; then
            bad "$f is $(stat -c '%a %U:%G' "$f"), should be 600 root"
        fi
    done
done
if pgrep -a turnserver | grep -q -- '--static-auth-secret'; then
    bad "coturn carries the TURN secret on its command line, where ps shows it to everyone"
elif pgrep turnserver >/dev/null; then
    ok "coturn keeps the TURN secret off its command line"
fi
# The value a unit's environment files give a variable, the last file winning. Compared,
# never printed.
env_file_value() {
    local f x v=""
    for f in $(systemctl show -p EnvironmentFiles --value "$1" | grep -oE '/[^ ]+'); do
        [ -r "$f" ] || continue
        x=$(sed -n "s/^[[:space:]]*$2=//p" "$f" | tail -n 1)
        [ -n "$x" ] && v=$x
    done
    v=${v%\"}; v=${v#\"}; v=${v%\'}; v=${v#\'}
    printf '%s' "$v"
}
if [[ " ${units[*]} " == *" hollow-push "* ]]; then
    push_token=$(env_file_value hollow-push PUSH_TOKEN)
    if [ -z "$push_token" ]; then
        bad "the push sidecar has no PUSH_TOKEN: any local process can push to every phone with its credential"
    elif [[ " ${units[*]} " == *" hollow-relay "* ]] && [ "$(env_file_value hollow-relay HOLLOW_PUSH_TOKEN)" != "$push_token" ]; then
        bad "the relay's HOLLOW_PUSH_TOKEN is not the sidecar's PUSH_TOKEN, so the sidecar refuses every push"
    else
        ok "the push sidecar takes pushes only from the relay (PUSH_TOKEN set)"
    fi
fi

# The operator denylist (relay-uws/src/deny_list.h): root's to write, the relay's to read,
# and readable by the relay's own reader. A missing or unreadable file keeps the list a
# running relay holds and the one a restart carries over, but nothing new reaches it.
if [[ " ${units[*]} " == *" hollow-relay "* ]]; then
    echo "Denylist"
    relay_exec=$(systemctl show -p ExecStart --value hollow-relay)
    deny=$(grep -oE -- '--denylist-file [^ ;]+' <<<"$relay_exec" | head -n 1 | cut -d' ' -f2)
    relay_bin=$(sed -n 's/.*path=\([^ ;]*\).*/\1/p' <<<"$relay_exec" | head -n 1)
    relay_user=$(systemctl show -p User --value hollow-relay)
    relay_group=$(systemctl show -p Group --value hollow-relay)
    if [ -z "$deny" ]; then
        bad "the relay names no --denylist-file, so it looks for denylist.json in its working directory"
    elif [ ! -f "$deny" ]; then
        bad "$deny is missing: write a valid one (sudo hollow-relay-setup --deny check says what it holds)"
    else
        if [ "$(stat -c '%a %U %G' "$deny")" != "640 root ${relay_group:-hollow-relay}" ]; then
            bad "$deny is $(stat -c '%a %U:%G' "$deny"), should be 640 root:${relay_group:-hollow-relay}"
        elif [ -n "$relay_user" ] && sudo -u "$relay_user" test -w "$deny" 2>/dev/null; then
            bad "the relay can rewrite its own denylist $deny"
        else
            ok "$deny is root's to write and the relay's to read"
        fi
        if [ -z "$relay_bin" ] || [ ! -x "$relay_bin" ]; then
            bad "the relay's program is not there to read $deny"
        elif out=$("$relay_bin" --check-denylist "$deny" 2>&1); then
            # Only the counts: the 32-hex warning is for the moment an entry is added.
            ok "$deny reads: $(head -1 <<<"${out#ok: }")"
        else
            bad "$deny does not read ($out): the relay keeps its previous list until it does"
        fi
    fi
    # Access keys (SELF_HOSTING.md "Members-only relay"): a keys.json that is there but does
    # not read shuts the relay to everyone until it does (HOL-SEC-220). No file = open relay.
    echo "Access keys"
    keys=$(grep -oE -- '--keys-file [^ ;]+' <<<"$relay_exec" | head -n 1 | cut -d' ' -f2)
    if [ -z "$keys" ] || [ ! -e "$keys" ]; then
        ok "no keys file: the relay is open to everyone"
    elif [ -n "$relay_user" ] && ! sudo -u "$relay_user" test -r "$keys" 2>/dev/null; then
        bad "the relay cannot read $keys, so it refuses every login: make it 640 root:${relay_group:-hollow-relay}"
    elif [ -z "$relay_bin" ] || [ ! -x "$relay_bin" ]; then
        bad "the relay's program is not there to read $keys"
    elif out=$("$relay_bin" --check-keys "$keys" 2>&1); then
        ok "$keys reads: $(head -1 <<<"${out#ok: }")"
    else
        bad "$keys does not read, so the relay refuses every login until it does (${out#unreadable: })"
    fi
fi
# The connection limits, breaker mode and client floor the relay's environment sets
# (SELF_HOSTING.md "Connection limits"): read the way the relay reads them, numbers only.
if [[ " ${units[*]} " == *" hollow-relay "* ]] && [ -n "$relay_bin" ] && [ -x "$relay_bin" ]; then
    limit_env=()
    for k in CONN_LIMIT_IPV4 CONN_LIMIT_IPV6 CONN_RATE_IPV4 CONN_RATE_IPV6 LOGIN_WINDOW_PER_BLOCK \
        LOGIN_WINDOW_TOTAL CONNECTED_LIMIT BREAKER_MODE OLD_CLIENTS CLIENT_FLOOR; do
        v=$(env_file_value hollow-relay "$k")
        [ -n "$v" ] && limit_env+=("$k=$v")
    done
    if out=$(env -i "${limit_env[@]}" "$relay_bin" --check-limits 2>&1); then
        ok "connection limits: $(grep -m1 '^ok: ' <<<"$out" | sed 's/^ok: //')"
    else
        bad "a connection limit in the relay's environment was not taken as written: $(grep -m1 '^warning: ' <<<"$out" | sed 's/^warning: //')"
    fi
fi

echo "Private keys"
open_keys=$(find /etc/letsencrypt/archive /etc/hollow-relay /etc/hollow-push /etc/hollow-forwarder \
    /etc/hollow-turn /etc/hollow-duckdns /var/lib/hollow-relay /var/lib/hollow-forwarder \
    /var/lib/hollow-installer -type f \
    \( -name 'privkey*' -o -name '*.key' -o -name 'service-account*.json' -o -name '*.env' \
       -o -name '*.toml' -o -name '*.db' \) \
    -perm /o+r 2>/dev/null)
if [ -z "$open_keys" ]; then
    ok "no private key or secret file is readable by every account"
else
    bad "readable by every account: $(echo "$open_keys" | tr '\n' ' ')"
fi
closed=1
for d in /etc/hollow-relay /etc/hollow-push /etc/hollow-forwarder /etc/hollow-turn /etc/hollow-duckdns \
    /var/lib/hollow-relay /var/lib/hollow-forwarder /var/lib/hollow-installer; do
    [ -d "$d" ] || continue
    mode=$(stat -c %a "$d")
    if [ "${mode: -1}" != 0 ]; then
        bad "$d is $(stat -c '%a %U:%G' "$d"), open to every account"
        closed=0
    fi
done
not_root=$(find /etc/hollow-relay /etc/hollow-push /etc/hollow-forwarder /etc/hollow-turn /etc/hollow-duckdns \
    ! -user root 2>/dev/null)
if [ -n "$not_root" ]; then
    bad "settings a service account owns, and so may rewrite: $(echo "$not_root" | tr '\n' ' ')"
    closed=0
fi
[ "$closed" = 1 ] && ok "the services' settings and state are root-owned and closed to other accounts"
# The report key lives only in memory and the restart snapshot; an older relay kept it here.
old_report_keys=$(find /var/lib/hollow-relay -maxdepth 2 -name 'reports*.key' 2>/dev/null)
if [ -z "$old_report_keys" ]; then
    ok "no report key on the disk beside the reports"
else
    bad "a report key on the disk lets a copy of it test who reported whom: $(echo "$old_report_keys" | tr '\n' ' ')"
fi
# report_copies <dir>: copies of the reports the relay leaves for the operator. A damaged file
# kept aside still holds counts and fingerprints until someone deletes it, and a backup with
# no reports file beside it is a reset the relay finishes only at its next start. Each fails
# on purpose: both are the operator's to look at, and neither is there on a clean box.
report_copies() {
    local damaged orphans="" b
    damaged=$(find "$1" -maxdepth 2 -name 'reports*.damaged-*' 2>/dev/null)
    while IFS= read -r b; do
        [ -n "$b" ] && [ ! -e "${b%.bak}" ] && orphans="$orphans$b "
    done < <(find "$1" -maxdepth 2 -name 'reports*.bak' 2>/dev/null)
    if [ -n "$damaged" ]; then
        bad "a damaged reports file was kept aside; look at it, then delete it: $(echo "$damaged" | tr '\n' ' ')"
    fi
    if [ -n "$orphans" ]; then
        bad "a reports backup is left without its reports file; restart the relay or delete it: $orphans"
    fi
    if [ -z "$damaged" ] && [ -z "$orphans" ]; then
        ok "no copy of the reports left aside"
    fi
}
report_copies /var/lib/hollow-relay
if [ -d /etc/letsencrypt/renewal-hooks ] && grep -rqE 'chmod[^;]*(644|o\+r|a\+r)' /etc/letsencrypt/renewal-hooks 2>/dev/null; then
    bad "a certbot renewal hook makes certificate files readable by everyone again"
fi

echo "Sandbox"
for u in "${units[@]}"; do
    score=$(systemd-analyze security "$u" --no-pager 2>/dev/null | tail -n 1 | grep -oE '[0-9]+\.[0-9]+' | head -n 1)
    if [ -n "$score" ] && awk -v s="$score" 'BEGIN { exit !(s <= 2.0) }'; then
        ok "$u is sandboxed (exposure $score)"
    else
        bad "$u exposure ${score:-unknown}, above 2.0"
    fi
    [ "$(systemctl show -p LimitCORE --value "$u")" = 0 ] || bad "$u may write a core dump (LimitCORE is not 0)"
done
# The relay advertises the forwarder that runs here, or nothing would use it.
if [[ " ${units[*]} " == *" hollow-forwarder "* ]] && [[ " ${units[*]} " == *" hollow-relay "* ]]; then
    fwd_conf=$(systemctl show -p ExecStart --value hollow-forwarder | sed -n 's/.*--config \([^ ;]*\).*/\1/p' | head -n 1)
    fwd_exe=$(systemctl show -p ExecStart --value hollow-forwarder | sed -n 's/.*path=\([^ ;]*\).*/\1/p' | head -n 1)
    fwd_user=$(systemctl show -p User --value hollow-forwarder)
    # Both streams in a variable: a file under a guessable name in a shared
    # folder could be planted by any local account.
    fwd_out=$(runuser -u "${fwd_user:-hollow-fwd}" -- "$fwd_exe" --config "${fwd_conf:-/etc/hollow-forwarder/forwarder.toml}" \
        --print-peer-id 2>&1) || true
    fwd_id=$(printf '%s\n' "$fwd_out" | sed -n '/^12D3KooW[1-9A-HJ-NP-Za-km-z]*$/{p;q}')
    fwd_old=0
    case "$fwd_out" in *'unknown arg --print-peer-id'*) fwd_old=1 ;; esac
    # A forwarder from before --print-peer-id names its id only in the journal, on each start.
    [[ "$fwd_id" =~ ^12D3KooW[1-9A-HJ-NP-Za-km-z]+$ ]] || fwd_id=$(journalctl -u hollow-forwarder -o cat 2>/dev/null |
        sed -n 's/.*forwarder peer_id: \(12D3KooW[1-9A-HJ-NP-Za-km-z]*\).*/\1/p' | tail -n 1)
    if [ -z "$fwd_id" ] && [ "$fwd_old" = 1 ]; then
        echo "  skip  the forwarder's id: this forwarder is older than --print-peer-id and names its id only in the journal when it starts"
    elif [ -z "$fwd_id" ]; then
        bad "the forwarder has no identity yet (it has never started)"
    elif systemctl show -p ExecStart --value hollow-relay | grep -q -- "--forwarder-peer-id $fwd_id"; then
        ok "the relay advertises the forwarder that runs here"
    else
        bad "the relay does not advertise this forwarder ($fwd_id): set --forwarder-peer-id"
    fi
fi
# The push sender's IP wall must still let it reach this machine's resolver,
# or no wake-up ever leaves. The lookup runs under the unit's own address rules.
if [[ " ${units[*]} " == *" hollow-push "* ]]; then
    probe_name=ntfy.sh
    if ! getent ahosts "$probe_name" >/dev/null 2>&1; then
        echo "  skip  the push sender's name lookups: this machine cannot look up $probe_name either"
    elif systemd-run --quiet --wait --pipe --collect \
            -p User="$(systemctl show -p User --value hollow-push)" \
            -p IPAddressAllow="$(systemctl show -p IPAddressAllow --value hollow-push)" \
            -p IPAddressDeny="$(systemctl show -p IPAddressDeny --value hollow-push)" \
            getent ahosts "$probe_name" </dev/null >/dev/null 2>&1; then
        ok "the push sender can look up names through its address wall"
    else
        bad "the push sender cannot look up names: its IPAddressDeny blocks the resolver in /etc/resolv.conf (run the setup again to allow it)"
    fi
fi
if [[ " ${units[*]} " == *" hollow-relay "* ]]; then
    if [ "$(systemctl show -p NotifyAccess --value hollow-relay)" = main ] &&
       [ "$(systemctl show -p FileDescriptorStoreMax --value hollow-relay)" -ge 1 ]; then
        ok "the relay hands its buffers across a restart (NotifyAccess, FileDescriptorStoreMax)"
    else
        bad "the relay has no restart handoff: buffers and push tokens end with every restart"
    fi
    # The running relay and the program its next start runs both carry the repaired TLS
    # layer (src/usockets_ssl.c); test/run_tests.sh keeps this mark equal to the source's.
    tls_mark="hollow-tls-read-repair 2"
    tls_seen=0
    tls_bad=0
    relay_pid=$(systemctl show -p MainPID --value hollow-relay)
    if [ "${relay_pid:-0}" -gt 0 ] 2>/dev/null; then
        tls_seen=1
        grep -qaF "$tls_mark" "/proc/$relay_pid/exe" ||
            { bad "the running relay lacks the repaired TLS layer (src/usockets_ssl.c): rebuild, install and restart it"; tls_bad=1; }
    fi
    relay_exe=$(systemctl show -p ExecStart --value hollow-relay | sed -n 's/.*path=\([^ ;]*\).*/\1/p' | head -n 1)
    if [ -n "$relay_exe" ] && [ -f "$relay_exe" ]; then
        tls_seen=1
        grep -qaF "$tls_mark" "$relay_exe" ||
            { bad "$relay_exe lacks the repaired TLS layer (src/usockets_ssl.c): rebuild and install it"; tls_bad=1; }
    fi
    if [ "$tls_seen" = 0 ]; then
        bad "no running relay or relay program to check for the repaired TLS layer"
    elif [ "$tls_bad" = 0 ]; then
        ok "the relay reads TLS through the repaired layer"
    fi
fi

# certbot in the setup's own Python environment renews as root, twice a day.
renew=hollow-certbot-renew
if [ "$(systemctl show -p LoadState --value "$renew" 2>/dev/null)" = loaded ]; then
    echo "Certificate renewal"
    boxed=1
    for p in NoNewPrivileges=yes ProtectSystem=strict ProtectHome=yes PrivateTmp=yes PrivateDevices=yes \
             RestrictSUIDSGID=yes RestrictNamespaces=yes LimitCORE=0; do
        if [ "$(systemctl show -p "${p%%=*}" --value "$renew")" != "${p#*=}" ]; then
            bad "$renew runs certbot as root without ${p}"
            boxed=0
        fi
    done
    for c in $(systemctl show -p CapabilityBoundingSet --value "$renew"); do
        case "$c" in
        cap_chown|cap_dac_override|cap_fowner|cap_net_bind_service) ;;
        *) bad "$renew keeps $c, which certbot and its deploy hook do not need"; boxed=0 ;;
        esac
    done
    [ "$boxed" = 1 ] && ok "$renew runs certbot in a sandbox"
    venv=$(systemctl show -p ExecStart --value "$renew" | sed -n 's/.*path=\([^ ;]*\).*/\1/p' | head -n 1)
    venv=${venv%/bin/certbot}
    if [ -d "$venv" ]; then
        open=$(find "$venv" ! -type l \( ! -user root -o -perm /022 \) 2>/dev/null | head -n 3)
        if [ -z "$open" ]; then
            ok "only root can change certbot's Python environment in $venv"
        else
            bad "certbot runs as root from files other accounts may change: $(echo "$open" | tr '\n' ' ')"
        fi
        reqs=$(dirname "$0")/certbot-requirements.txt
        if [ ! -f "$reqs" ]; then
            echo "  skip  certbot's packages: no certbot-requirements.txt beside this script to compare with"
        elif [ "$(cat "$venv/hollow-requirements.sha256" 2>/dev/null)" = "$(sha256sum <"$reqs" | cut -d' ' -f1)" ]; then
            ok "certbot's packages are the ones the setup pins by hash"
        else
            bad "an older setup installed certbot's packages without pinned hashes. Update the relay with sudo hollow-relay-setup"
        fi
    else
        bad "$renew runs $venv/bin/certbot, which is not there"
    fi
fi

echo "Disk"
if [ -z "$(swapon --noheadings 2>/dev/null)" ]; then ok "no swap"; else bad "swap is on: relay memory can be paged to the disk"; fi
case "$(sysctl -n kernel.core_pattern)" in
    "|/bin/false") ok "core dumps off" ;;
    *) bad "kernel.core_pattern is $(sysctl -n kernel.core_pattern), not |/bin/false" ;;
esac
# kdump writes ALL memory, the relay's buffers and its restart snapshot included.
if [ "$(cat /sys/kernel/kexec_crash_loaded 2>/dev/null)" = 1 ]; then
    bad "a crash kernel is loaded (kdump): a kernel crash writes all memory to /var/crash"
elif systemctl is-enabled --quiet kdump-tools 2>/dev/null; then
    bad "kdump-tools is enabled: the next boot loads a crash kernel that writes all memory to /var/crash"
else
    ok "no kernel crash dumps (kdump off)"
fi
if [ -n "$(find /var/crash -mindepth 1 -maxdepth 1 2>/dev/null | head -n 1)" ]; then
    bad "/var/crash is not empty: a crash report or dump already sits on the disk"
fi
if systemd-analyze cat-config systemd/journald.conf 2>/dev/null | grep -E '^Storage=' | tail -n 1 | grep -q volatile; then
    ok "the journal lives in memory only"
else
    bad "the journal is not Storage=volatile"
fi
if systemctl is-active --quiet rsyslog && [ -f /var/log/syslog ]; then
    tag="hollow-check-$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
    logger -t "$tag" "check-host probe"
    logger -t turnserver "check-host probe $tag"
    sleep 2
    if grep -q "$tag:" /var/log/syslog; then
        bad "rsyslog writes hollow-* lines to /var/log/syslog"
    else
        ok "rsyslog keeps hollow-* lines off the disk"
    fi
    if grep -q "turnserver: check-host probe $tag" /var/log/syslog; then
        bad "rsyslog writes coturn's lines (client addresses) to /var/log/syslog"
    else
        ok "rsyslog keeps coturn's lines off the disk"
    fi
fi
turn_logs=$(find /var/log /var/tmp /tmp -maxdepth 3 -type f \( -name 'turn_*.log' -o -name 'turnserver*.log' \) 2>/dev/null)
if [ -z "$turn_logs" ]; then
    ok "no TURN log file on the disk"
else
    bad "TURN log files on the disk: $(echo "$turn_logs" | tr '\n' ' ')"
fi
if command -v ufw >/dev/null 2>&1; then
    if ufw status verbose | grep -q "Logging: off"; then
        ok "the firewall logs nothing (its log records client addresses)"
    else
        bad "ufw logging is on: blocked packets, client addresses included, go to /var/log/ufw.log"
    fi
fi

echo "TURN"
# What coturn runs with: its config file, then its command line. Never printed, the
# file holds the TURN secret.
turn_settings() {
    local pid=$1 conf="" i arg next
    local -a args
    mapfile -d '' -t args < "/proc/$pid/cmdline"
    for ((i = 1; i < ${#args[@]}; i++)); do
        arg=${args[$i]}
        case "$arg" in
            -c) conf=${args[$((i + 1))]:-}; i=$((i + 1)) ;;
            --conf-file=*) conf=${arg#--conf-file=} ;;
            --*=*) echo "${arg#--}" ;;
            --*)
                next=${args[$((i + 1))]:-}
                if [ -n "$next" ] && [ "${next#-}" = "$next" ]; then
                    echo "${arg#--}=$next"
                    i=$((i + 1))
                else
                    echo "${arg#--}"
                fi ;;
        esac
    done
    # Through the process's own root, so a container's file is read too.
    conf=/proc/$pid/root${conf:-/etc/turnserver.conf}
    [ -r "$conf" ] && sed -e 's/#.*//' -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' \
        -e 's/^\([^ =]*\)[[:space:]]*=[[:space:]]*/\1=/' -e 's/^\([^ =]*\)[[:space:]]\{1,\}/\1=/' "$conf"
}
turn_pids=$(pgrep -x turnserver)
[ -n "$turn_pids" ] || echo "  (coturn is not running)"
own_addrs=" $(ip -o addr show | awk '{print $4}' | cut -d/ -f1 | tr '\n' ' ') "
for pid in $turn_pids; do
    settings=$(turn_settings "$pid")
    has() { grep -qxF -- "$1" <<<"$settings"; }
    if has no-cli; then ok "coturn has no admin console"; else bad "coturn's admin console is on (no-cli is missing)"; fi
    if has log-file=/dev/null; then
        ok "coturn writes no log file"
    else
        bad "coturn writes a log file (log-file is not /dev/null): TURN sessions and client addresses reach the disk"
    fi
    if has denied-peer-ip=0.0.0.0-255.255.255.255 && has denied-peer-ip=::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff; then
        # Behind 1:1 NAT the host's public address is coturn's external-ip.
        mapped=" $(sed -n 's/^external-ip=\([^/]*\).*/\1/p' <<<"$settings" | tr '\n' ' ') "
        stray=""
        while read -r a; do
            [ -n "$a" ] || continue
            [[ "$own_addrs" == *" $a "* ]] || [[ "$mapped" == *" $a "* ]] || stray="$stray $a"
        done < <(sed -n 's/^allowed-peer-ip=//p' <<<"$settings")
        if [ -z "$stray" ]; then
            ok "TURN relays only to this host (peer lock)"
        else
            bad "TURN may relay to addresses that are not this host's:$stray"
        fi
    else
        bad "TURN may relay anywhere: the peer lock (deny every address, allow this host back) is missing"
    fi
    if has no-tcp-relay; then ok "TURN relays no TCP"; else bad "TURN relays TCP (no-tcp-relay is missing)"; fi

    # The port lock (turn-port-lock.sh): on this host's own address TURN reaches coturn's
    # relay ports and the forwarder's, nothing else listening there.
    lock=/usr/local/sbin/hollow-turn-port-lock
    [ -x "$lock" ] || lock=$(dirname "$0")/turn-port-lock.sh
    min=$(sed -n 's/^min-port=//p' <<<"$settings" | tail -n 1)
    max=$(sed -n 's/^max-port=//p' <<<"$settings" | tail -n 1)
    fwd_ports=""
    fwd_user=hollow-fwd
    turn_uid=$(awk '/^Uid:/ { print $2 }' "/proc/$pid/status")
    fwd_conf=/etc/hollow-forwarder/forwarder.toml
    if [ ! -r "$fwd_conf" ] && command -v docker >/dev/null 2>&1; then
        # Under Docker the forwarder writes its settings inside its compose service's
        # container, read through its own root, and runs as that image's uid.
        for cid in $(docker ps -q --filter label=com.docker.compose.service=forwarder 2>/dev/null); do
            fpid=$(docker inspect -f '{{.State.Pid}}' "$cid" 2>/dev/null)
            [[ $fpid =~ ^[1-9][0-9]*$ ]] || continue
            fcfg=$(tr '\0' '\n' < "/proc/$fpid/cmdline" 2>/dev/null | sed -n '/^--config$/{n;p;q;}')
            if [ -n "$fcfg" ]; then
                fwd_conf=/proc/$fpid/root$fcfg
                fwd_user=$(awk '/^Uid:/ { print $2 }' "/proc/$fpid/status")
                break
            fi
        done
    fi
    if [ -r "$fwd_conf" ]; then
        fmin=$(sed -n 's/^udp_port_min *= *\([0-9]*\).*/\1/p' "$fwd_conf")
        fmax=$(sed -n 's/^udp_port_max *= *\([0-9]*\).*/\1/p' "$fwd_conf")
        fwd_ports="${fmin:-40000}-${fmax:-40199}"
    fi
    lock_out=$(TURN_USER=$turn_uid \
               TURN_PEERS="$(sed -n 's/^allowed-peer-ip=//p' <<<"$settings" | tr '\n' ' ')" \
               TURN_PORTS="${min:-49152}-${max:-65535}" FORWARDER_PORTS="$fwd_ports" FORWARDER_USER="$fwd_user" \
               bash "$lock" check 2>&1)
    lock_rc=$?
    lock_failed=0
    while read -r line; do
        case "$line" in
            "ok "*) ok "${line#ok    }" ;;
            "FAIL "*) bad "${line#FAIL  }"; lock_failed=1 ;;
            done) ;;
            ?*) bad "$line"; lock_failed=1 ;;
        esac
    done <<<"$lock_out"
    # A check that died part way printed only its first lines, every one of them ok.
    if [ "$(tail -n 1 <<<"$lock_out")" != "done" ]; then
        bad "the TURN port lock check stopped before its end (exit $lock_rc)"
    elif [ "$lock_rc" != 0 ] && [ "$lock_failed" = 0 ]; then
        bad "the TURN port lock check failed (exit $lock_rc)"
    fi
    if [ "$(systemctl is-active hollow-turn-port-lock-refresh.timer 2>/dev/null)" = active ]; then
        ok "the TURN port lock loads again every minute"
    else
        bad "hollow-turn-port-lock-refresh.timer is not running: a flushed firewall leaves TURN unlocked"
    fi
done

# The public address TURN and the forwarder use against where the relay's name points, and
# the follower that keeps them together (deploy/address-follow.sh, HOL-SEC-214).
if [ -r /etc/hollow-relay/install.conf ]; then
    echo "Public address"
    follow_out=$(bash "$(dirname "$0")/address-follow.sh" check 2>&1)
    while read -r line; do
        case "$line" in
            "ok "*) ok "${line#ok    }" ;;
            "FAIL "*) bad "${line#FAIL  }" ;;
            "skip "*) echo "  $line" ;;
            done) ;;
            ?*) bad "$line" ;;
        esac
    done <<<"$follow_out"
    [ "$(tail -n 1 <<<"$follow_out")" = "done" ] || bad "the public address check stopped before its end"
fi

if command -v docker >/dev/null 2>&1; then
    hollow_cids=$(docker ps -q --filter label=com.docker.compose.service 2>/dev/null | while read -r c; do
        docker inspect -f '{{index .Config.Labels "com.docker.compose.project.config_files"}} {{.ID}}' "$c" 2>/dev/null
    done | awk '$1 ~ /relay-uws\/docker-compose\.yml/ {print $2}')
    if [ -n "$hollow_cids" ]; then
        echo "Docker"
        for c in $hollow_cids; do
            read -r cname ltype ltag < <(docker inspect -f '{{.Name}} {{.HostConfig.LogConfig.Type}} {{index .HostConfig.LogConfig.Config "tag"}}' "$c")
            cname=${cname#/}
            if [ "$ltype" != journald ]; then
                bad "$cname logs through $ltype, which keeps its lines on the disk"
            elif [ "${ltag#hollow-}" = "$ltag" ]; then
                bad "$cname's journal lines carry no hollow- tag, so rsyslog copies them to /var/log"
            else
                ok "$cname logs to the journal as $ltag"
            fi
        done
        if systemctl is-active --quiet rsyslog && [ -f /var/log/syslog ]; then
            dtag="hollow-check-docker-$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
            # shellcheck disable=SC2086 # one word per container
            dimage=$(docker inspect -f '{{.Config.Image}}' $hollow_cids 2>/dev/null | head -n 1)
            if docker run --rm --log-driver journald --log-opt tag="$dtag" --entrypoint /bin/echo "$dimage" \
                    "check-host probe $dtag" >/dev/null 2>&1; then
                sleep 2
                if grep -q "check-host probe $dtag" /var/log/syslog; then
                    bad "rsyslog writes the containers' hollow-* lines to /var/log/syslog"
                else
                    ok "rsyslog keeps the containers' lines off the disk"
                fi
            else
                echo "  skip  the Docker log probe: no container could start from $dimage"
            fi
        fi
    fi
fi

# The fair-share shaper (hollow-cake.service, AR-01): CAKE as the root queue of
# the device the default route leaves through, under the line's speed, so it is
# the bottleneck and shares the upload per destination host. Reads the setup's
# settings (or none, for a shaper set up by hand); an off there is a choice.
#   check_fair_share <settings file> <1 when a relay runs here> [<sysfs net dir>]
check_fair_share() {
    local conf=$1 relay_here=$2 net=${3:-/sys/class/net} want dev mbit route qd bw have speed failed=0
    want=$(sed -n 's/^HOLLOW_CAKE=//p' "$conf" 2>/dev/null | tail -n 1)
    if [ "$want" = off ]; then
        ok "the fair-share shaper (CAKE) is off by the operator's choice"
        return 0
    fi
    [ -r "$conf" ] || [ "$relay_here" = 1 ] || return 0
    route=$(ip -o -4 route show default 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "dev") { print $(i + 1); exit } }')
    [ -n "$route" ] || route=$(ip -o -6 route show default 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "dev") { print $(i + 1); exit } }')
    dev=$(sed -n 's/^HOLLOW_CAKE_DEV=//p' "$conf" 2>/dev/null | tail -n 1)
    mbit=$(sed -n 's/^HOLLOW_CAKE_MBIT=//p' "$conf" 2>/dev/null | tail -n 1)
    [ -n "$dev" ] || dev=$route
    if [ -z "$dev" ]; then
        bad "no default route, so nothing shares this machine's upload fairly"
        return 0
    fi
    qd=$(tc -j qdisc show dev "$dev" root 2>/dev/null)
    if [[ "$qd" != *'"kind":"cake"'* ]]; then
        if [ -r "$conf" ]; then
            bad "the fair-share shaper (CAKE) is not on $dev (journalctl -u hollow-cake says why; a kernel without sch_cake needs linux-modules-extra-$(uname -r) on Ubuntu)"
        else
            bad "one host can take all of $dev's upload: no fair-share shaper (CAKE), and no settings for one in $conf (the setup turns it on, SELF_HOSTING.md says how by hand)"
        fi
        return 0
    fi
    bw=$(sed -n 's/.*"bandwidth":\([0-9][0-9]*\).*/\1/p' <<<"$qd" | head -n 1)
    have=$(( ${bw:-0} / 125000 ))
    if [ -z "$bw" ] || [ "$bw" = 0 ]; then
        bad "CAKE on $dev has no bandwidth, so it never fills and shares nothing"; failed=1
    elif [[ "$mbit" =~ ^[0-9]{1,6}$ ]] && [ "$bw" != $(( 10#$mbit * 125000 )) ]; then
        bad "CAKE on $dev runs at $have Mbit/s, not the $mbit Mbit/s its settings name (sudo systemctl restart hollow-cake)"; failed=1
    fi
    speed=$(cat "$net/$dev/speed" 2>/dev/null)
    if [ "$failed" = 0 ] && [[ "$speed" =~ ^[0-9]{2,6}$ ]] && [ "$have" -ge "$speed" ]; then
        bad "CAKE on $dev at $have Mbit/s is not under the line's $speed Mbit/s, so it never fills and shares nothing"; failed=1
    fi
    if [[ "$qd" != *'"diffserv":"besteffort"'* ]]; then
        bad "CAKE on $dev lets a client jump the queue by marking its packets (besteffort is missing)"; failed=1
    fi
    if [[ "$qd" != *'"flowmode":"dual-dsthost"'* ]]; then
        bad "CAKE on $dev does not share per destination host (dual-dsthost is missing)"; failed=1
    fi
    if [ -n "$route" ] && [ "$dev" != "$route" ]; then
        bad "CAKE sits on $dev, but the default route leaves through $route"; failed=1
    fi
    if [ -r "$conf" ] && ! systemctl is-enabled --quiet hollow-cake; then
        bad "hollow-cake.service is not enabled, so the shaper is gone after a reboot"; failed=1
    fi
    [ "$failed" = 0 ] && ok "the upload is shared fairly between the hosts this machine sends to (CAKE, $have Mbit/s on $dev)"
    return 0
}

echo "Fair share"
relay_here=0
{ [[ " ${units[*]} " == *" hollow-relay "* ]] || [ -n "${hollow_cids:-}" ]; } && relay_here=1
check_fair_share /etc/hollow-relay/cake.env "$relay_here"

if command -v fail2ban-client >/dev/null 2>&1; then
    echo "fail2ban"
    if fail2ban-client ping 2>/dev/null | grep -q pong && fail2ban-client status sshd >/dev/null 2>&1; then
        ok "fail2ban is running and watches SSH logins"
    else
        bad "fail2ban is not running or has no sshd jail (journalctl -u fail2ban says why)"
    fi
fi

# check_base_security: on a system built on Ubuntu or Debian (Linux Mint),
# unattended-upgrades must take the base's security archive, and a software
# source must serve it, or the packages from the base never get security fixes.
check_base_security() {
    local want
    hollow_os_base
    [ "$HOLLOW_OS_DERIVED" = 1 ] || return 0
    want=$(hollow_base_security_dropin "$HOLLOW_OS_BASE" "$HOLLOW_OS_BASE_CODENAME" | sed -n 's/^ *"\(.*\)";$/\1/p' | head -n 1)
    if apt-config dump Unattended-Upgrade::Origins-Pattern 2>/dev/null | grep -qF "\"$want\""; then
        ok "security updates come from $HOLLOW_OS_BASE_NAME's archive, which this system is built on"
    else
        bad "this system is built on $HOLLOW_OS_BASE_NAME, and unattended-upgrades does not take that archive's security updates (Unattended-Upgrade::Origins-Pattern lacks $want); sudo hollow-relay-setup adds it"
    fi
    if hollow_base_security_served "$HOLLOW_OS_BASE" "$HOLLOW_OS_BASE_CODENAME"; then
        ok "a software source serves $HOLLOW_OS_BASE_NAME's security archive ($HOLLOW_OS_BASE_CODENAME-security)"
    else
        bad "no software source serves $HOLLOW_OS_BASE_NAME's security archive ($HOLLOW_OS_BASE_CODENAME-security, apt-cache policy lists none), so the packages from $HOLLOW_OS_BASE_NAME get no security updates; add that archive to the software sources"
    fi
}

# Installed is not enough: apt's daily job runs it only when both periodic
# settings are on (hollow_auto_upgrades in lib/host.sh), and Debian sets neither.
if command -v unattended-upgrade >/dev/null 2>&1; then
    echo "Security updates"
    periodic() { apt-config dump 2>/dev/null | sed -n "s/^APT::Periodic::$1 \"\(.*\)\";\$/\1/p" | tail -n 1; }
    lists=$(periodic Update-Package-Lists)
    upgrade=$(periodic Unattended-Upgrade)
    if [ -n "$lists" ] && [ "$lists" != 0 ] && [ "$lists" != 0d ] && [ -n "$upgrade" ] && [ "$upgrade" != 0 ] && [ "$upgrade" != 0d ]; then
        ok "unattended-upgrades installs security updates every day"
    else
        bad "unattended-upgrades is installed but apt never runs it (APT::Periodic::Update-Package-Lists \"${lists:-unset}\", Unattended-Upgrade \"${upgrade:-unset}\"); sudo dpkg-reconfigure -plow unattended-upgrades turns it on"
    fi
    # A derivative's own origin brings no security updates (lib/host.sh).
    if [ -r "$(dirname "$0")/lib/host.sh" ]; then
        # shellcheck source=lib/host.sh
        . "$(dirname "$0")/lib/host.sh"
        check_base_security
    fi
fi

echo "SSH"
# Keywords in lower case: OpenSSH 10.5 (Ubuntu 26.10) prints them as written in sshd_config.
sshd_t=$(sshd -T 2>/dev/null | awk 'NF { $1 = tolower($1); print }')
if [ -z "$sshd_t" ]; then
    bad "sshd -T printed no settings, so password and root logins cannot be checked"
else
    if echo "$sshd_t" | grep -qx "passwordauthentication no"; then ok "password logins off"; else bad "SSH password logins are on"; fi
    # Only a setting sshd printed counts as off.
    root_login=$(echo "$sshd_t" | awk '$1 == "permitrootlogin" { v = $2 } END { print v }')
    case "$root_login" in
    yes) bad "root may log in over SSH with a password" ;;
    no | prohibit-password | without-password | forced-commands-only) ok "no root password login" ;;
    "") bad "sshd -T printed no PermitRootLogin setting, so root's login cannot be checked" ;;
    *) bad "sshd -T gives PermitRootLogin $root_login, which this check does not know, so root's login cannot be checked" ;;
    esac
fi

echo ""
if [ "$fail" = 0 ]; then echo "All checks passed."; else echo "Some checks FAILED."; fi
exit $fail
