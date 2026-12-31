#!/bin/bash
# Tests for scripts/build_relay_binaries.sh: what gets built is exactly one
# commit, and what its tarballs hold. The storage box's is also checked the way
# SELF_HOSTING.md tells people to, with the guide's own commands. Each tree case
# runs `--check-only` in a throwaway git repository (made here, with its own two
# submodules), never in this checkout.
#   bash relay-uws/test/release_feed/build_tree_tests.sh
# BUILD_SCRIPT points the tests at another copy of the script (mutation runs).
set -u
export LC_ALL=C
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
script=${BUILD_SCRIPT:-$repo/scripts/build_relay_binaries.sh}
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
pass=0
fail=0
ok() { pass=$((pass + 1)); printf '  ok %s\n' "$1"; }
bad() { fail=$((fail + 1)); printf 'FAIL %s\n' "$1"; [ -n "${2:-}" ] && printf '     %s\n' "$2"; }
g() { git -c user.name=test -c user.email=test@example.invalid -c protocol.file.allow=always -c init.defaultBranch=main "$@"; }

for sub in uSockets uWebSockets; do
    mkdir -p "$root/$sub" && echo "$sub" > "$root/$sub/README"
    g -C "$root/$sub" init -q && g -C "$root/$sub" add -A && g -C "$root/$sub" commit -qm one
done
# <dir>: a superproject with the script, version.h and both submodules, committed.
make_repo() {
    local d=$1
    mkdir -p "$d/scripts" "$d/relay-uws/src"
    cp "$script" "$d/scripts/build_relay_binaries.sh"
    cp "$repo/scripts/relay_binaries.Dockerfile" "$d/scripts/"
    printf '#define HOLLOW_RELAY_VERSION "0.12.2"\n' > "$d/relay-uws/src/version.h"
    g -C "$d" init -q
    g -C "$d" submodule --quiet add "$root/uSockets" relay-uws/uSockets
    g -C "$d" submodule --quiet add "$root/uWebSockets" relay-uws/uWebSockets
    g -C "$d" add -A && g -C "$d" commit -qm base
}
# <label> <expected rc 0|1> <text the output must hold> <setup run in the repo>
case_() {
    local d="$root/r.$RANDOM$RANDOM" out rc
    make_repo "$d"
    (cd "$d" && eval "$4") > /dev/null 2>&1
    out=$(SOURCE_DATE_EPOCH='' bash "$d/scripts/build_relay_binaries.sh" --check-only 2>&1)
    rc=$?
    [ "$rc" != 0 ] && rc=1
    if [ "$rc" = "$2" ] && [[ $out == *"$3"* ]]; then ok "$1"; else bad "$1" "rc $rc: $out"; fi
}

case_ "a clean checkout passes and names its commit" 0 "clean at " ':'
case_ "the commit time is the default SOURCE_DATE_EPOCH" 0 "SOURCE_DATE_EPOCH 1700000000" \
    'GIT_COMMITTER_DATE=@1700000000 git -c user.name=t -c user.email=t@e.invalid commit -q --amend --no-edit'
case_ "an edited tracked file refuses" 1 "not committed" 'echo x >> relay-uws/src/version.h'
case_ "a staged change refuses" 1 "not committed" 'echo x > new.txt && git add new.txt'
case_ "an untracked file refuses" 1 "not committed" 'echo x > relay-uws/src/extra.cpp'
case_ "an uninitialised submodule refuses" 1 "git submodule update --init" 'git submodule deinit -q -f relay-uws/uSockets'
# git status reports it too, so either check may be the one that refuses.
case_ "a submodule at another commit refuses" 1 "refusing to build" \
    'echo two >> relay-uws/uWebSockets/README && git -C relay-uws/uWebSockets -c user.name=t -c user.email=t@e.invalid commit -qam two'
case_ "an edited file inside a submodule refuses" 1 "not committed" 'echo x >> relay-uws/uSockets/README'
case_ "a submodule folder that is not a submodule refuses" 1 "is not a checked-out submodule" \
    'git rm -q --cached relay-uws/uSockets && rm -rf relay-uws/uSockets .gitmodules && git config -f .gitmodules submodule.relay-uws/uWebSockets.path relay-uws/uWebSockets && git config -f .gitmodules submodule.relay-uws/uWebSockets.url ../uWebSockets && mkdir -p relay-uws/uSockets && echo x > relay-uws/uSockets/README && git add -A && git -c user.name=t -c user.email=t@e.invalid commit -qm plain'
out=$(bash -c 'cd / && bash "$1" --check-only' _ "$script" 2>&1)
# The script's own checkout is used, wherever it is run from.
[[ $out == *"clean at "* || $out == *"not committed"* ]] && ok "the checks look at the script's own checkout" \
    || bad "the checks look at the script's own checkout" "$out"

# --- packing: the setup's copy rides along, and the same files give the same bytes ---
lib=$repo/relay-uws/deploy/lib/release_feed.sh
pack_case() { # <stage dir> <umask>: stages the setup from this checkout plus stand-in programs
    local s=$1
    rm -rf "$s" && mkdir -p "$s"
    (umask "$2" && bash "$script" --stage-setup "$repo" "$s/setup") || return 1
    printf '\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x03\x00\x3e\x00' > "$s/hollow-relay"
    cp "$s/hollow-relay" "$s/hollow-forwarder"
    chmod 0755 "$s/hollow-relay" "$s/hollow-forwarder"
    printf 'version=0.12.2\nbuild=0\ncommit=%s\n' "$(printf '%040d' 0)" > "$s/VERSION"
    chmod 0644 "$s/VERSION"
}
pack_case "$root/p1" 022 && SOURCE_DATE_EPOCH=1700000000 bash "$script" --pack "$root/p1" "$root/t1.tar.gz"
pack_case "$root/p2" 077 && find "$root/p2" -exec touch -d @1800000000 {} + && sleep 1 &&
    SOURCE_DATE_EPOCH=1700000000 bash "$script" --pack "$root/p2" "$root/t2.tar.gz"
if [ -s "$root/t1.tar.gz" ] && cmp -s "$root/t1.tar.gz" "$root/t2.tar.gz"; then
    ok "the same files pack to the same bytes, whatever their times and the umask"
else
    bad "the same files pack to the same bytes, whatever their times and the umask"
fi
listing=$(TZ=UTC tar -tvzf "$root/t1.tar.gz" --numeric-owner --full-time 2>&1)
names=$(tar -tzf "$root/t1.tar.gz")
[ "$names" = "$(printf '%s\n' "$names" | LC_ALL=C sort)" ] && ok "members are sorted" || bad "members are sorted" "$names"
[ -z "$(printf '%s\n' "$listing" | awk '$2 != "0/0"')" ] && ok "every member is root's" || bad "every member is root's" "$listing"
[ -z "$(printf '%s\n' "$listing" | grep -v ' 2023-11-14 22:13:20 ')" ] && ok "every member carries SOURCE_DATE_EPOCH" \
    || bad "every member carries SOURCE_DATE_EPOCH" "$(printf '%s\n' "$listing" | head -3)"
[ -z "$(printf '%s\n' "$listing" | grep -v '^-')" ] && ok "only files, no folder entries" || bad "only files, no folder entries"
[ "$(od -An -tx1 -j4 -N4 "$root/t1.tar.gz" | tr -d ' ')" = 00000000 ] && ok "gzip carries no time" || bad "gzip carries no time"
want=$( (cd "$repo/relay-uws" && find deploy -type f | sed 's|^|setup/|'; echo setup/install.sh) | LC_ALL=C sort)
got=$(printf '%s\n' "$names" | grep '^setup/' | grep -v '^setup/push-sidecar/')
[ "$got" = "$want" ] && ok "the setup's copy holds install.sh and all of deploy/" || bad "the setup's copy holds install.sh and all of deploy/" "$(diff <(echo "$want") <(echo "$got") | head)"
for f in index.js fcm.js unifiedpush.js package.json package-lock.json hollow-push.service; do
    printf '%s\n' "$names" | grep -qx "setup/push-sidecar/$f" && ok "it holds push-sidecar/$f" || bad "it holds push-sidecar/$f"
done
[ -z "$(printf '%s\n' "$names" | grep -E '^setup/push-sidecar/(test|node_modules|Dockerfile)')" ] && ok "and none of the push sender's tests or image files" \
    || bad "and none of the push sender's tests or image files"
tar -tvzf "$root/t1.tar.gz" | grep -q -- '-rwxr-xr-x .* setup/install.sh$' && ok "install.sh stays runnable" || bad "install.sh stays runnable"
if bash -c 'source "$1"; _hf_tar_listing_ok "$2"' _ "$lib" "$root/t1.tar.gz"; then ok "the installers' check takes the packed tarball"
else bad "the installers' check takes the packed tarball"; fi
b=$(sed -n 's/^SETUP_PUSH_FILES="\(.*\)"$/\1/p' "$script")
n=$(sed -n 's/^SETUP_PUSH_FILES="\(.*\)"$/\1/p' "$repo/relay-uws/deploy/lib/native.sh")
[ -n "$b" ] && [ "$b" = "$n" ] && ok "the build and the installer copy the same push files" || bad "the build and the installer copy the same push files" "[$b] [$n]"

# A setup that cannot start is never packed: every box would refuse it.
bad_repo="$root/badrepo"
mkdir -p "$bad_repo" && cp -R "$repo/relay-uws" "$bad_repo/" 2>/dev/null; cp -R "$repo/push-sidecar" "$bad_repo/"
rm -rf "$bad_repo/relay-uws/uWebSockets" "$bad_repo/relay-uws/uSockets" "$bad_repo/relay-uws/build"
if out=$(bash "$script" --stage-setup "$bad_repo" "$root/okstage" 2>&1); then ok "a setup that starts is staged"
else bad "a setup that starts is staged" "$out"; fi
printf 'false\n' >> "$bad_repo/relay-uws/deploy/lib/questions.sh"
if out=$(bash "$script" --stage-setup "$bad_repo" "$root/badstage" 2>&1); then
    bad "a setup that cannot start is never staged for packing"
else
    [[ $out == *"does not start"* ]] && ok "a setup that cannot start is never staged for packing" \
        || bad "a setup that cannot start is never staged for packing" "$out"
fi

# --- the storage box's own tarball ---
box_v=$(bash "$script" --box-version "$repo")
[[ $box_v =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] && ok "the storage box's version comes from its Cargo.toml" || bad "the storage box's version comes from its Cargo.toml" "$box_v"
mkdir -p "$root/loose/rust/hollow_blobd"
printf '[package]\nname = "hollow_blobd"\nversion = "0.2.0-rc1"\n\n[dependencies]\nx = 1\n\n[lib]\nversion = "1.2.3"\n' > "$root/loose/rust/hollow_blobd/Cargo.toml"
out=$(bash "$script" --box-version "$root/loose" 2>&1) && bad "a loose version stops the build" "$out" || ok "a loose version stops the build"

# The commit the files name has to be real, and the box's source unchanged since: a
# throwaway repository with just what the statement reads.
src=$root/box_src
mkdir -p "$src/rust/hollow_blobd/src/node" "$src/rust/hollow_core/src/node" "$src/relay-uws/deploy"
cp "$repo"/rust/hollow_blobd/Cargo.{toml,lock} "$src/rust/hollow_blobd/"
cp "$repo/LICENSE" "$src/" && cp "$repo"/relay-uws/deploy/hollow-blobd.* "$src/relay-uws/deploy/"
printf '#[path = "../../../hollow_core/src/node/shared.rs"]\npub mod shared;\n' > "$src/rust/hollow_blobd/src/node/mod.rs"
echo one > "$src/rust/hollow_core/src/node/shared.rs" && echo one > "$src/rust/hollow_core/src/node/other.rs"
g -C "$src" init -q && g -C "$src" add -A && g -C "$src" commit -qm box
commit=$(git -C "$src" rev-parse HEAD)
echo two > "$src/rust/hollow_core/src/node/other.rs" && g -C "$src" commit -qam "not the box"
printf 'program' > "$root/prog"
printf 'notices' > "$root/notices"
box_case() { # <out folder> <umask> <arch> [commit]
    rm -rf "$root/bx" && mkdir -p "$1"
    (umask "$2" && bash "$script" --stage-box "$repo" "$root/bx" "$3" "$root/prog" "$root/notices" "${4:-$commit}") &&
        SOURCE_DATE_EPOCH=1700000000 bash "$script" --pack "$root/bx" "$1/hollow-blobd-$box_v-linux-$3.tar.gz"
}
box=hollow-blobd-$box_v-linux-x86_64
box_case "$root/b1" 022 x86_64 && box_case "$root/b1" 022 aarch64
box_case "$root/b2" 077 x86_64
if [ -s "$root/b1/$box.tar.gz" ] && cmp -s "$root/b1/$box.tar.gz" "$root/b2/$box.tar.gz"; then ok "the storage box packs to the same bytes, whatever the umask"
else bad "the storage box packs to the same bytes, whatever the umask"; fi
want="$box/LICENSE
$box/THIRD_PARTY_NOTICES.txt
$box/VERSION
$box/hollow-blobd
$box/hollow-blobd.env.example
$box/hollow-blobd.service"
got=$(tar -tzf "$root/b1/$box.tar.gz")
[ "$got" = "$want" ] && ok "it holds its six files in one folder" || bad "it holds its six files in one folder" "$got"
modes=$(tar -tvzf "$root/b1/$box.tar.gz" | awk '{print $1}' | tr '\n' ' ')
[ "$modes" = "-rw-r--r-- -rw-r--r-- -rw-r--r-- -rwxr-xr-x -rw-r--r-- -rw-r--r-- " ] && ok "only the program is runnable" || bad "only the program is runnable" "$modes"
[ "$(tar -xzOf "$root/b1/$box.tar.gz" "$box/VERSION")" = "version=$box_v
commit=$commit" ] && ok "its VERSION names the commit" || bad "its VERSION names the commit"
bash "$script" --stage-box "$repo" "$root/bx" x86_64 "$root/nothing" "$root/notices" "$commit" 2> /dev/null \
    && bad "a missing program is never packed" || ok "a missing program is never packed"

need() { bash "$script" --check-box-needed "$@" > /dev/null 2>&1; }
need libgcc_s.so.1 libm.so.6 libc.so.6 ld-linux-aarch64.so.1 && ok "the libraries every system has pass" || bad "the libraries every system has pass"
need libc.so.6 libcrypto.so.3 && bad "another library stops the build" || ok "another library stops the build"
need && bad "a program whose libraries cannot be read stops it" || ok "a program whose libraries cannot be read stops it"
printf '%s\n' "https://crates.io/crates/" "Apache License" "libsqlite3-sys" "SQLite" "BoringSSL" "ring, from the crate ring 0.17.14" > "$root/n.txt"
bash "$script" --check-box-notices "$root/n.txt" && ok "whole notices pass" || bad "whole notices pass"
grep -v BoringSSL "$root/n.txt" > "$root/n2.txt"
bash "$script" --check-box-notices "$root/n2.txt" 2> /dev/null && bad "notices without ring's part stop the build" || ok "notices without ring's part stop the build"

# --- the release's signed statement names the storage box's files ---
prov() { python3 -c 'import sys; sys.path.insert(0, sys.argv[1]); import release_provenance as r; r.REPO = sys.argv[3]; print(*[n + " " + c for n, c in r.box_artifacts(sys.argv[2])], sep="\n")' "$repo/scripts" "$1" "$src" 2>&1; }
export PYTHONDONTWRITEBYTECODE=1
[ "$(prov "$root/b1")" = "hollow-blobd-$box_v-linux-x86_64.tar.gz $commit
hollow-blobd-$box_v-linux-aarch64.tar.gz $commit" ] && ok "the statement takes both files and their commit" || bad "the statement takes both files and their commit" "$(prov "$root/b1")"
mkdir -p "$root/b0"
# <expected text> <label> <arguments>: the whole script, on seven stand-in apps and no native pins.
main_case() {
    local out want=$1 label=$2
    shift 2
    out=$(python3 -c 'import sys; sys.path.insert(0, sys.argv[1]); import release_provenance as r
r.REPO = sys.argv[2]; r.native_dependencies = lambda *a: []; r.tool_version = lambda *a: "x"; r.main(sys.argv[3:])' "$repo/scripts" "$src" "$@" 2>&1)
    [[ $out == *"$want"* ]] && ok "$label" || bad "$label" "$out"
}
python3 -c 'import sys; sys.path.insert(0, sys.argv[1]); import release_provenance as r
for p, *_ in r.ARTIFACTS: open(sys.argv[2] + "/" + p.format(v="9.8.7"), "w").write("x")
open(sys.argv[2] + "/hollow-9.8.7-b5-win64.zip", "w").write("x")' "$repo/scripts" "$root/b0"
main_case "no hollow-blobd-$box_v tarballs" "a release without the storage box's files stops" 9.8.7 "$root/b0"
[ ! -e "$root/b0/hollow-9.8.7.provenance.json" ] && ok "and writes no statement" || bad "and writes no statement"
echo x > "$root/b0/hollow-blobd-0.0.9-linux-x86_64.tar.gz"
main_case "(only hollow-blobd-0.0.9-linux-x86_64.tar.gz): people check" "so does one with another version's, and names them" 9.8.7 "$root/b0"
main_case "(7 subjects" "--no-box says a release has none" 9.8.7 "$root/b0" --no-box
main_case "subjects, commit" "a quick patch needs none" 9.8.7 "$root/b0" --build 5
cp "$root/b1/"* "$root/b0/"
main_case "(9 subjects" "a release names the seven files and the box's two" 9.8.7 "$root/b0"
main_case "--no-box, but hollow-blobd-$box_v" "--no-box beside the files is refused" 9.8.7 "$root/b0" --no-box
# The box's commit is not HEAD here, and a Windows checkout gives the lockfile CRLF.
lock_case() { python3 -c 'import json, sys; print(*[d["digest"]["sha256"] for d in json.load(open(sys.argv[1]))["predicate"]["buildDefinition"]["resolvedDependencies"] if d.get("name") == "rust/hollow_blobd/Cargo.lock"])' "$root/b0/hollow-9.8.7.provenance.json"; }
lock=$(git -C "$src" show HEAD:rust/hollow_blobd/Cargo.lock | sha256sum | cut -d ' ' -f 1)
[ "$(lock_case)" = "$lock" ] && ok "the statement names the box's lockfile, whatever commit the box is from" || bad "the statement names the box's lockfile, whatever commit the box is from" "$(lock_case)"
git -C "$src" config core.autocrlf true && sed -i.bak 's/$/\r/' "$src/rust/hollow_blobd/Cargo.lock" && rm "$src/rust/hollow_blobd/Cargo.lock.bak"
main_case "(9 subjects" "a Windows checkout is not a changed box" 9.8.7 "$root/b0"
[ "$(lock_case)" = "$lock" ] && ok "and its lockfile has the digest of the file in git" || bad "and its lockfile has the digest of the file in git" "$(lock_case)"
git -C "$src" config core.autocrlf false && git -C "$src" checkout -q -- rust/hollow_blobd/Cargo.lock
[[ $(prov "$root/b2") == *"needs both machines' files"* ]] && ok "one machine alone is refused" || bad "one machine alone is refused" "$(prov "$root/b2")"
box_case "$root/b2" 022 aarch64 "$(printf '%040d' 8)"
[[ $(prov "$root/b2") == *"different commits"* ]] && ok "two commits are refused" || bad "two commits are refused" "$(prov "$root/b2")"
cp "$root/b1/$box.tar.gz" "$root/b2/hollow-blobd-$box_v-linux-aarch64.tar.gz"
[[ $(prov "$root/b2") == *"no readable VERSION"* ]] && ok "a file under the wrong name is refused" || bad "a file under the wrong name is refused" "$(prov "$root/b2")"
head -c 300 "$root/b1/$box.tar.gz" > "$root/b2/$box.tar.gz"
[[ $(prov "$root/b2") == "$box.tar.gz has no readable VERSION"* ]] && ok "a cut-off tarball is refused by name" || bad "a cut-off tarball is refused by name" "$(prov "$root/b2")"
mkdir -p "$root/b3"
box_case "$root/b3" 022 x86_64 "$(printf '%040d' 7)" && box_case "$root/b3" 022 aarch64 "$(printf '%040d' 7)"
[[ $(prov "$root/b3") == *"not part of this branch"* ]] && ok "a commit this repository does not have is refused" || bad "a commit this repository does not have is refused" "$(prov "$root/b3")"
side=$(g -C "$src" commit-tree "$commit^{tree}" -p "$commit" -m side)
box_case "$root/b3" 022 x86_64 "$side" && box_case "$root/b3" 022 aarch64 "$side"
[[ $(prov "$root/b3") == *"not part of this branch"* ]] && ok "a commit of another branch is refused" || bad "a commit of another branch is refused" "$(prov "$root/b3")"
# <label> <file>: the box's source with that file changed, committed or not.
changed_case() {
    local out
    echo x >> "$src/$2"
    out=$(prov "$root/b1")
    [[ $out == *"changed since"*"$2"* ]] && ok "$1" || bad "$1" "$out"
    g -C "$src" commit -qam changed
    out=$(prov "$root/b1")
    [[ $out == *"changed since"*"$2"* ]] && ok "$1, committed" || bad "$1, committed" "$out"
    g -C "$src" reset -q --hard HEAD~1
}
changed_case "a box whose code changed is refused" rust/hollow_blobd/src/node/mod.rs
changed_case "so is one whose shared hollow_core file changed" rust/hollow_core/src/node/shared.rs
changed_case "so is one whose service file changed" relay-uws/deploy/hollow-blobd.service
shared=$(python3 -c 'import sys; sys.path.insert(0, sys.argv[1]); import release_provenance as r; print(*r.box_sources())' "$repo/scripts")
for f in crypto/safety_number identity/native_identity identity/roster node/hbp_auth; do
    [[ " $shared " == *" rust/hollow_core/src/$f.rs "* ]] && ok "hollow_core's $f.rs counts as the box's source" || bad "hollow_core's $f.rs counts as the box's source" "$shared"
done

# --- what SELF_HOSTING.md tells people to type, on a throwaway key ---
guide=$repo/relay-uws/SELF_HOSTING.md
section=$(awk '/^## A storage box$/ { f = 1; next } f && /^## / { exit } f' "$guide")
# <text>: the shell block that has it.
block() { printf '%s\n' "$section" | awk -v t="$1" '/^```bash$/ { f = 1; b = ""; next } /^```$/ && f { if (index(b, t)) { printf "%s", b; exit } f = 0 } f { b = b $0 "\n" }'; }
# A box that changed gets a new version, and the guide's command has to follow.
[[ $(block "release=") == *"box=hollow-blobd-$box_v-linux-\$(uname -m)"* ]] && ok "the guide downloads this version" || bad "the guide downloads this version ($box_v): change its name and the release beside it" "$(block "release=")"
. "$lib"
pem=$( (printf '%b' "$(printf '302a300506032b6570032100%s' "$(_hf_release_keys)" | sed 's/../\\x&/g')") | base64)
[[ $(block "BEGIN PUBLIC KEY") == *"
$pem
"* ]] && ok "the guide's key is the release key" || bad "the guide's key is the release key" "$pem"
g_dir=$root/guide
mkdir -p "$g_dir"
openssl genpkey -algorithm ed25519 -out "$g_dir/key" 2> /dev/null
mine=$(openssl pkey -in "$g_dir/key" -pubout | sed -n 2p)
check=$(block "BEGIN PUBLIC KEY")
check=${check/"$pem"/$mine}
# <file>: a statement in release_provenance.py's own layout, naming both files.
make_statement() {
    python3 - "$repo/scripts" "$root/b1" "$1" "$src" << 'EOF'
import json, os, sys
sys.path.insert(0, sys.argv[1])
import release_provenance as r
r.REPO = sys.argv[4]
boxes = r.box_artifacts(sys.argv[2])
doc = {"_type": "x", "subject": [{"name": "hollow-9.8.7.dmg", "digest": {"sha256": "a" * 64}}]
       + [{"name": n, "digest": {"sha256": r.sha256_file(os.path.join(sys.argv[2], n))}} for n, _ in boxes],
       "predicate": {"byproducts": [{"name": n, "annotations": {"builtOn": "linux-vm", "commit": c}} for n, c in boxes]}}
with open(sys.argv[3], "w", newline="\n") as f:
    json.dump(doc, f, indent=2)
    f.write("\n")
EOF
}
make_statement "$g_dir/s.json"
sign_as() { # <feed name>
    { printf 'hollow-feed-sig-v1\0%s\0' "$1"; cat "$g_dir/s.json"; } > "$g_dir/m"
    openssl pkeyutl -sign -inkey "$g_dir/key" -rawin -in "$g_dir/m" -out "$g_dir/m.sig" && base64 < "$g_dir/m.sig" | tr -d '\n'
}
# <label> <ok|no> <change, run in the download folder>
guide_case() {
    local d="$g_dir/run" out rc
    rm -rf "$d" && mkdir -p "$d" && cp "$root/b1/$box.tar.gz" "$d/" && cp "$g_dir/s.json" "$d/hollow-9.8.7.provenance.json" &&
        sign_as provenance > "$d/hollow-9.8.7.provenance.json.sig"
    (cd "$d" && eval "$3")
    out=$(cd "$d" && box=$box release=hollow-9.8.7 bash -c "$check" 2>&1)
    rc=$?
    if [ "$2" = ok ]; then
        [ "$rc" = 0 ] && [[ $out == *"Signature Verified Successfully"*"$box.tar.gz: OK"* ]] && ok "$1" || bad "$1" "rc $rc: $out"
    else
        [ "$rc" != 0 ] && [[ $out != *": OK"* ]] && ok "$1" || bad "$1" "rc $rc: $out"
    fi
}
guide_case "the guide's check passes what we released" ok ':'
guide_case "it refuses a changed download" no "echo x >> $box.tar.gz"
guide_case "it refuses a changed list" no 'sed -i.bak "s/9.8.7/9.8.6/" hollow-9.8.7.provenance.json'
guide_case "it refuses a list that does not name the file" no \
    'grep -v hollow-blobd "$g_dir/s.json" > x && mv x hollow-9.8.7.provenance.json; cp "$g_dir/s.json" "$g_dir/keep"; cp hollow-9.8.7.provenance.json "$g_dir/s.json"; sign_as provenance > hollow-9.8.7.provenance.json.sig; mv "$g_dir/keep" "$g_dir/s.json"'
guide_case "it refuses a signature made for another feed" no 'sign_as relay > hollow-9.8.7.provenance.json.sig'
guide_case "it refuses a missing download" no "rm $box.tar.gz"

for f in $(block "sudo useradd" | grep -oE 'hollow-blobd(\.service|\.env\.example)? /' | cut -d ' ' -f 1 | sort -u) hollow-blobd.env.example; do
    tar -tzf "$root/b1/$box.tar.gz" | grep -qx "$box/$f" && ok "the folder holds $f, which the guide installs" || bad "the folder holds $f, which the guide installs"
done
# What the guide puts on the machine, its removal takes away.
removal=$(block "rm -rf /var/lib/hollow-blobd")
for p in /usr/local/bin/hollow-blobd /etc/hollow-blobd /etc/systemd/system/hollow-blobd.service \
    /etc/letsencrypt/renewal-hooks/deploy/hollow-blobd.sh /etc/cron.daily/hollow-blobd \
    /etc/systemd/system/hollow-certbot-renew.service.d/hollow-blobd.conf; do
    [[ $section == *"$p"* ]] && printf '%s\n' "$removal" | grep '^sudo rm ' | tr ' ' '\n' | grep -qx -- "$p" &&
        ok "the guide's removal deletes $p" || bad "the guide's removal deletes $p" "$removal"
done
# The certificate hook, with the folders and the owner replaced.
hook=$(block "renewal-hooks/deploy/hollow-blobd.sh" | awk '/<<.END.$/ { f = 1; next } /^END$/ { exit } f')
mkdir -p "$g_dir/live" "$g_dir/etc" "$g_dir/bin"
printf '#!/bin/sh\nwhile [ $# -gt 4 ]; do case "$1" in -o|-g) echo "$2" >> "%s/owners"; shift 2 ;; *) break ;; esac; done\nexec %s "$@"\n' "$g_dir" "$(command -v install)" > "$g_dir/bin/install"
chmod 0755 "$g_dir/bin/install"
printf '%s\n' "$hook" | sed "s|/etc/letsencrypt/live/relay|$g_dir/live|; s|/etc/hollow-blobd|$g_dir/etc|" > "$g_dir/hook.sh"
echo cert1 > "$g_dir/live/fullchain.pem"; echo key1 > "$g_dir/live/privkey.pem"
if PATH=$g_dir/bin:$PATH sh "$g_dir/hook.sh" && echo cert2 > "$g_dir/live/fullchain.pem" && PATH=$g_dir/bin:$PATH sh "$g_dir/hook.sh" &&
    [ "$(cat "$g_dir/etc/fullchain.pem" "$g_dir/etc/privkey.pem")" = "cert2
key1" ] && [ "$(ls "$g_dir/etc" | wc -l | tr -d ' ')" = 2 ] && [ "$(sort -u "$g_dir/owners" | tr '\n' ' ')" = "hollow-blobd root " ] &&
    [ "$(find "$g_dir/etc" -type f -perm 0640 | wc -l | tr -d ' ')" = 2 ]; then ok "the guide's certificate script replaces the box's copy at each renewal"
else bad "the guide's certificate script replaces the box's copy at each renewal" "$(ls -l "$g_dir/etc")"; fi

echo "build_tree: $pass passed, $fail failed"
[ "$fail" = 0 ]
