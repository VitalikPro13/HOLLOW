#!/usr/bin/env python3
"""Write the SLSA build provenance for a release (SLSA Build L1, AR-35).

Run on the Windows PC after every artifact is in installer\\Output and BEFORE
sign_manifest.ps1, which stays the last step:

    python scripts\\release_provenance.py X.Y.Z installer\\Output
    python scripts\\release_provenance.py X.Y.Z installer\\Output --build N   (quick patch)

It writes installer\\Output\\hollow-X.Y.Z.provenance.json (a patch:
hollow-X.Y.Z-bN.provenance.json over the hollow-X.Y.Z-bN-* files it rebuilt,
which build_release.ps1 names from APP_BUILD): an in-toto
Statement v1 with a SLSA Provenance v1 predicate naming the sha256 of each of
the seven published artifacts and of the storage box program's two files (their
version is its own; a release without them needs --no-box), the source commit (plus a digest of the
tracked diff against it, since the release commit lands after go-live), the
lockfiles, the pinned native binaries the builds took from outside the repo
(ffmpeg, OpenSSL's libcrypto and the mdk DLLs are checked against the copies
inside the Windows zip; the mdk archives and the Android WebRTC AAR are the
pins the builds enforce),
the host each artifact was built on and this host's toolchain.
The file is published next to the artifacts and on the GitHub release.

The diff digest covers only this host's tracked files: untracked files are
left out (they would make the digest unreproducible), and the trees the Linux
VM and the Mac mini built from are not covered at all; their builtOn entries
are claims, not evidence.

sign_manifest.ps1 -LocalDir then signs it with the manifest key under its own
domain (hollow-manifest feed-sign --feed provenance, written to
hollow-X.Y.Z.provenance.json.sig) and refuses unless every subject hashes to
the files beside it. Check a download with
`hollow-manifest feed-verify <file> <file>.sig --feed provenance --pubkey <key>`
(a key from MANIFEST_SIGNING_PUBKEYS in rust/hollow_core/src/api/updater.rs).
"""
import argparse
import datetime
import hashlib
import json
import os
import re
import struct
import subprocess
import sys
import tarfile
import zipfile
import zlib

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SOURCE_URI = "git+https://github.com/VitalikPro13/HOLLOW"
BUILD_TYPE = "https://anonlisten.com/hollow/provenance/release-build/v1"
BUILDER_ID = "https://anonlisten.com/hollow/provenance/release-hosts/v1"
LOCKFILES = ["rust/hollow_core/Cargo.lock", "pubspec.lock"]
FFMPEG_PINS = "third_party/ffmpeg/ffmpeg_pins.txt"
OPENSSL_PIN = "third_party/openssl/openssl_win64_pin.txt"
MDK_PIN = "third_party/mdk/mdk_pin.cmake"
GRADLE_VERIFICATION = "android/gradle/verification-metadata.xml"
MDK_WIN_DLLS = "third_party/mdk/mdk_windows_x64_dlls.txt"
DEFAULT_OPENSSL_BIN = r"C:\Program Files\OpenSSL-Win64\bin"
# Where fvp extracts the pinned mdk archive (release_pins_guard.ps1 reads the same copy).
DEFAULT_MDK_BIN = os.path.join(REPO, "windows", "flutter", "ephemeral", ".plugin_symlinks", "fvp", "windows",
                               "mdk-sdk", "bin", "x64")
STALE_DLL = re.compile(r"^(ffmpeg-[0-9]+|mdk(-[A-Za-z0-9]+)?)\.dll$")

# The seven published artifacts and the host that builds each (release skill, steps 4-6).
ARTIFACTS = [
    ("hollow-{v}-win64-setup.exe", "windows-pc", "scripts/build_release.ps1"),
    ("hollow-{v}-win64.zip", "windows-pc", "scripts/build_release.ps1"),
    ("hollow-{v}-android.apk", "mac-mini", "scripts/build_android_release.sh"),
    ("hollow-{v}-linux.tar.gz", "linux-vm", "scripts/build_linux_release.sh"),
    ("hollow-{v}-linux-x86_64.flatpak", "linux-vm", "scripts/build_linux_release.sh"),
    ("hollow-{v}.dmg", "mac-mini", "scripts/build_macos_release.sh"),
    ("hollow-{v}-macos.zip", "mac-mini", "scripts/build_macos_release.sh"),
]

# The storage box program (rust/hollow_blobd): both files, under its own version.
BOX_DIR = "rust/hollow_blobd"
BOX_CARGO = BOX_DIR + "/Cargo.toml"
BOX_LOCK = BOX_DIR + "/Cargo.lock"
# What its tarball holds from outside that folder.
BOX_PACKED = ("LICENSE", "relay-uws/deploy/hollow-blobd.env.example", "relay-uws/deploy/hollow-blobd.service")
BOX_ARCHES = ("x86_64", "aarch64")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def run(*cmd):
    try:
        out = subprocess.run(cmd, cwd=REPO, capture_output=True, check=True, shell=os.name == "nt")
        return out.stdout
    except (OSError, subprocess.CalledProcessError):
        return None


def tool_version(*cmd):
    out = run(*cmd)
    return out.decode("utf-8", "replace").strip().splitlines()[0] if out else "unknown"


def repo_text(rel):
    with open(os.path.join(REPO, rel), encoding="utf-8") as f:
        return f.read()


def pe_content_digest(data):
    """sha256 of a PE file minus what Authenticode signing rewrites (checksum,
    certificate directory, a trailing signature, zero-padded to 8 bytes like the
    padding signing adds), so a binary sign_release.ps1 signed still matches the
    pinned unsigned one. release_pins_guard.ps1 twin."""
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise SystemExit("not a PE file")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 4] != b"PE\0\0":
        raise SystemExit("no PE header")
    opt = pe + 24
    magic = struct.unpack_from("<H", data, opt)[0]
    if magic not in (0x10B, 0x20B):
        raise SystemExit("unknown PE optional header")
    certdir = opt + (112 if magic == 0x20B else 96) + 4 * 8
    cert_off, cert_size = struct.unpack_from("<II", data, certdir)
    b = bytearray(data)
    b[opt + 64:opt + 68] = bytes(4)
    b[certdir:certdir + 8] = bytes(8)
    if cert_size:
        if cert_off + cert_size != len(data):
            raise SystemExit("a signature that is not at the end of the file")
        del b[cert_off:]
    b.extend(bytes(-len(b) % 8))
    return hashlib.sha256(bytes(b)).hexdigest()


def pin_lines(rel, pattern):
    found = [m for m in (re.match(pattern, l.strip()) for l in repo_text(rel).splitlines()) if m]
    if len(found) != 1:
        raise SystemExit("%s: expected exactly one line matching %s" % (rel, pattern))
    return found[0]


def shipped_binary(zf, entry, source, pin, label):
    """The zip entry is the pinned source binary, signed by us or not."""
    if not os.path.isfile(source):
        raise SystemExit("%s: the pinned source %s is missing" % (label, source))
    with open(source, "rb") as f:
        src = f.read()
    if hashlib.sha256(src).hexdigest() != pin:
        raise SystemExit("%s: %s is not the pinned %s" % (label, source, pin))
    try:
        shipped = zf.read(entry)
    except KeyError:
        raise SystemExit("%s: the Windows zip has no %s" % (label, entry))
    digest = pe_content_digest(shipped)
    if digest != pe_content_digest(src):
        raise SystemExit("%s: %s in the Windows zip is not the pinned build" % (label, entry))
    return {"shippedSha256": hashlib.sha256(shipped).hexdigest(), "peContentSha256": digest}


def mdk_windows_dlls(cmake):
    """name -> sha256 of the mdk DLLs a Windows release ships, after checking the pin
    file names the archive mdk_pin.cmake pins (release_pins_guard.ps1 twin)."""
    lines = [l.strip() for l in repo_text(MDK_WIN_DLLS).splitlines() if l.strip() and not l.strip().startswith("#")]
    arch = [re.match(r"^archive\s+([0-9]+\.[0-9]+\.[0-9]+)\s+([0-9a-f]{64})$", l) for l in lines if l.startswith("archive")]
    win = re.search(r'if\(WIN32\)\s*set\(_hollow_mdk_asset "[^"]+"\)\s*set\(_hollow_mdk_file "[^"]+"\)\s*'
                    r'set\(_hollow_mdk_sha256 "([0-9a-f]{64})"\)', cmake)
    version = re.search(r'set\(HOLLOW_MDK_VERSION "([0-9.]+)"\)', cmake).group(1)
    if len(arch) != 1 or not arch[0] or not win or arch[0].groups() != (version, win.group(1)):
        raise SystemExit("%s does not name mdk_pin.cmake's Windows archive; re-extract it" % MDK_WIN_DLLS)
    dlls = {}
    for l in lines:
        if l.startswith("archive"):
            continue
        m = re.match(r"^([A-Za-z0-9_.-]+\.dll)\s+([0-9a-f]{64})$", l)
        if not m or m.group(1) in dlls:
            raise SystemExit("%s: bad or repeated line %r" % (MDK_WIN_DLLS, l))
        dlls[m.group(1)] = m.group(2)
    if "mdk.dll" not in dlls:
        raise SystemExit("%s pins no mdk.dll" % MDK_WIN_DLLS)
    return dlls


def native_dependencies(tag, artifact_dir, openssl_bin, mdk_bin):
    """The pinned binaries from outside the repo, as resolvedDependencies entries.
    ffmpeg, libcrypto and the mdk DLLs are checked inside the Windows zip when the
    release (or patch) has one."""
    deps = []
    cmake = repo_text(MDK_PIN)
    mdk_version = re.search(r'set\(HOLLOW_MDK_VERSION "([0-9.]+)"\)', cmake).group(1)
    mdk_dlls = mdk_windows_dlls(cmake)
    win_zip = os.path.join(artifact_dir, "hollow-%s-win64.zip" % tag)
    if os.path.isfile(win_zip):
        ff = pin_lines(FFMPEG_PINS, r"^win-x64\s+([0-9a-f]{64})\s+(https://\S+)$")
        ossl = pin_lines(OPENSSL_PIN, r"^([0-9]+\.[0-9]+\.[0-9]+)\s+([0-9a-f]{64})$")
        with zipfile.ZipFile(win_zip) as zf:
            names = zf.namelist()
            stale = [n for n in names if n == "libssl-3-x64.dll" or (STALE_DLL.match(n) and n not in mdk_dlls)]
            if stale:
                raise SystemExit("the Windows zip still carries %s; rebuild into a clean folder" % ", ".join(stale))
            ff_ship = shipped_binary(zf, "ffmpeg.exe", os.path.join(REPO, "vendor", "ffmpeg", "ffmpeg-win-x64.exe"),
                                     ff.group(1), "ffmpeg")
            os_ship = shipped_binary(zf, "libcrypto-3-x64.dll", os.path.join(openssl_bin, "libcrypto-3-x64.dll"),
                                     ossl.group(2), "OpenSSL")
            mdk_ship = {n: shipped_binary(zf, n, os.path.join(mdk_bin, n), d, "mdk") for n, d in mdk_dlls.items()}
        deps.append({"name": "ffmpeg (win-x64, ffmpeg.exe)", "uri": ff.group(2), "digest": {"sha256": ff.group(1)},
                     "annotations": dict(ff_ship, pinnedIn=FFMPEG_PINS)})
        deps.append({"name": "OpenSSL %s libcrypto-3-x64.dll" % ossl.group(1),
                     "uri": "pkg:generic/openssl@%s" % ossl.group(1), "digest": {"sha256": ossl.group(2)},
                     "annotations": dict(os_ship, pinnedIn=OPENSSL_PIN, source="Win64 OpenSSL, slproweb.com")})
        for n, d in mdk_dlls.items():
            deps.append({"name": "mdk-sdk %s %s (Windows)" % (mdk_version, n), "digest": {"sha256": d},
                         "annotations": dict(mdk_ship[n], pinnedIn=MDK_WIN_DLLS)})

    base = "https://github.com/wang-bin/mdk-sdk/releases/download/v%s/" % mdk_version
    pairs = re.findall(r'set\(_hollow_mdk_asset "([^"]+)"\)\s*\n\s*set\(_hollow_mdk_file "[^"]+"\)\s*\n'
                       r'\s*set\(_hollow_mdk_sha256 "([0-9a-f]{64})"\)', cmake)
    if len(pairs) != 2:
        raise SystemExit("%s: expected the Windows and Linux mdk pins" % MDK_PIN)
    for asset, digest in pairs:
        deps.append({"name": "mdk-sdk %s %s" % (mdk_version, asset), "uri": base + asset,
                     "digest": {"sha256": digest}, "annotations": {"pinnedIn": MDK_PIN}})

    xml = repo_text(GRADLE_VERIFICATION)
    for group, name, ver, body in re.findall(
            r'<component group="([^"]+)" name="([^"]+)" version="([^"]+)">(.*?)</component>', xml, re.S):
        for art, digest in re.findall(r'<artifact name="([^"]+\.aar)">\s*<sha256 value="([0-9a-f]{64})"', body):
            deps.append({"name": "%s:%s:%s (%s)" % (group, name, ver, art),
                         "uri": "pkg:maven/%s/%s@%s?type=aar" % (group, name, ver),
                         "digest": {"sha256": digest}, "annotations": {"pinnedIn": GRADLE_VERIFICATION}})
    return deps


def box_sources():
    """Everything in the repo the storage box's tarball is made of: its folder, the files
    that includes from hollow_core by #[path], and what is packed beside the program."""
    out = {BOX_DIR, *BOX_PACKED}
    for folder, _, names in os.walk(os.path.join(REPO, BOX_DIR, "src")):
        for name in names:
            if not name.endswith(".rs"):
                continue
            for m in re.finditer(r'^\s*#\[path\s*=\s*"([^"]+)"\]', repo_text(os.path.relpath(os.path.join(folder, name), REPO)), re.M):
                rel = os.path.relpath(os.path.normpath(os.path.join(folder, m.group(1))), REPO).replace(os.sep, "/")
                if not os.path.isfile(os.path.join(REPO, rel)):
                    raise SystemExit("%s includes %s, which is not there" % (name, rel))
                out.add(rel)
    return sorted(out)


def lockfiles(with_box):
    """The lockfiles' digests, of the bytes git stores: a Windows checkout has CRLF."""
    out = []
    for rel in LOCKFILES + ([BOX_LOCK] if with_box else []):
        path = os.path.join(REPO, rel)
        if os.path.isfile(path):
            with open(path, "rb") as f:
                data = f.read().replace(b"\r\n", b"\n")
            out.append({"name": rel, "digest": {"sha256": hashlib.sha256(data).hexdigest()}})
    return out


def box_artifacts(artifact_dir, optional=False):
    """The storage box program's files as (name, commit its VERSION names), both or
    none, built from what this tree holds. People check their download against this
    statement (SELF_HOSTING.md), so a folder without them stops unless `optional`."""
    found = re.search(r'^version = "([0-9]+\.[0-9]+\.[0-9]+)"$', repo_text(BOX_CARGO), re.M)
    if not found:
        raise SystemExit("%s has no three-part version" % BOX_CARGO)
    version = found.group(1)
    folders = ["hollow-blobd-%s-linux-%s" % (version, arch) for arch in BOX_ARCHES]
    here = [f for f in folders if os.path.isfile(os.path.join(artifact_dir, f + ".tar.gz"))]
    if not here:
        others = sorted(n for n in os.listdir(artifact_dir) if n.startswith("hollow-blobd-"))
        said = "no hollow-blobd-%s tarballs in %s%s" % (version, artifact_dir, " (only %s)" % ", ".join(others) if others else "")
        if not optional:
            raise SystemExit("%s: people check a storage box download against this statement, so put both there. "
                             "--no-box if this release has none" % said)
        print("NOTE: %s, so the statement names no storage box" % said, file=sys.stderr)
        return []
    if here != folders:
        raise SystemExit("only %s.tar.gz is in %s; the storage box needs both machines' files" % (here[0], artifact_dir))
    out = []
    for folder in folders:
        try:
            with tarfile.open(os.path.join(artifact_dir, folder + ".tar.gz"), "r:gz") as t:
                text = t.extractfile(folder + "/VERSION").read(4096).decode("ascii")
        except (KeyError, AttributeError, UnicodeDecodeError, tarfile.TarError, OSError, EOFError, zlib.error) as e:
            raise SystemExit("%s.tar.gz has no readable VERSION: %s" % (folder, e))
        m = re.fullmatch(r"version=(\S+)\ncommit=([0-9a-f]{40})\n", text)
        if not m or m.group(1) != version:
            raise SystemExit("%s.tar.gz says it is %r" % (folder, text))
        out.append((folder + ".tar.gz", m.group(2)))
    if out[0][1] != out[1][1]:
        raise SystemExit("the two storage box files were built from different commits; build them together")
    built = out[0][1]
    if run("git", "merge-base", "--is-ancestor", built, "HEAD") is None:
        raise SystemExit("the storage box files were built from %s, which is not part of this branch" % built)
    changed = run("git", "diff", "--name-only", built, "--", *box_sources())
    if changed is None:
        raise SystemExit("git cannot compare the storage box's source with %s" % built)
    if changed:
        raise SystemExit("the storage box changed since its files were built from %s, so build them again (under a new "
                         "version if %s is published): %s" % (built, version, ", ".join(changed.decode("utf-8", "replace").split())))
    return out


def uncommitted_change():
    """The tracked diff against HEAD, which anyone holding the same tree can recompute."""
    return run("git", "diff", "HEAD", "--binary") or b""


def release_tag(version, build):
    """hollow-<tag>-*: X.Y.Z for a release, X.Y.Z-bN for quick patch N."""
    return "%s-b%d" % (version, build) if build else version


def statement(version, artifact_dir, host, now, openssl_bin=DEFAULT_OPENSSL_BIN, build=0, mdk_bin=DEFAULT_MDK_BIN, no_box=False):
    """A release names all seven artifacts; a patch names the ones it rebuilt. A release
    names the storage box program's two files too, a patch when the folder has them."""
    tag = release_tag(version, build)
    subjects, byproducts, missing = [], [], []
    for pattern, built_on, script in ARTIFACTS:
        name = pattern.format(v=tag)
        path = os.path.join(artifact_dir, name)
        if not os.path.isfile(path):
            missing.append(name)
            continue
        subjects.append({"name": name, "digest": {"sha256": sha256_file(path)}})
        byproducts.append({"name": name, "annotations": {"builtOn": built_on, "buildScript": script}})
    if missing and not build:
        raise SystemExit("missing artifacts in %s: %s" % (artifact_dir, ", ".join(missing)))
    if not subjects:
        raise SystemExit("no hollow-%s-* artifacts in %s" % (tag, artifact_dir))
    boxes = box_artifacts(artifact_dir, optional=no_box or bool(build))
    if no_box and boxes:
        raise SystemExit("--no-box, but %s is in %s" % (boxes[0][0], artifact_dir))
    for name, box_commit in boxes:
        subjects.append({"name": name, "digest": {"sha256": sha256_file(os.path.join(artifact_dir, name))}})
        # A box that did not change since an older release keeps that release's files.
        byproducts.append({"name": name, "annotations": {"builtOn": "linux-vm", "commit": box_commit,
                                                         "buildScript": "scripts/build_relay_binaries.sh"}})

    commit = run("git", "rev-parse", "HEAD")
    if not commit:
        raise SystemExit("not a git checkout: the source commit is the point of the file")
    commit = commit.decode().strip()
    source = {"uri": SOURCE_URI, "commit": commit}
    change = uncommitted_change()
    if change:
        source["uncommittedDiffSha256"] = hashlib.sha256(change).hexdigest()

    deps = [{"uri": "%s@%s" % (SOURCE_URI, commit), "digest": {"gitCommit": commit}}]
    deps.extend(lockfiles(bool(boxes)))
    deps.extend(native_dependencies(tag, artifact_dir, openssl_bin, mdk_bin))
    params = {"version": version, "source": source}
    if build:
        params["build"] = build

    return {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": subjects,
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": {
            "buildDefinition": {
                "buildType": BUILD_TYPE,
                "externalParameters": params,
                "resolvedDependencies": deps,
            },
            "runDetails": {
                "builder": {
                    "id": BUILDER_ID,
                    "version": {
                        host: {
                            "flutter": tool_version("flutter", "--version"),
                            "rustc": tool_version("rustc", "--version"),
                            "cargo": tool_version("cargo", "--version"),
                        }
                    },
                },
                "metadata": {"invocationId": "hollow-%s" % tag, "finishedOn": now},
                "byproducts": byproducts,
            },
        },
    }


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("version", help="three-part release version, e.g. 0.13.0")
    ap.add_argument("artifact_dir", help="folder holding the seven artifacts and the storage box's two (installer\\Output)")
    ap.add_argument("--host", default="windows-pc", help="the host running this script")
    ap.add_argument("--openssl-bin", default=DEFAULT_OPENSSL_BIN,
                    help="the Win64 OpenSSL bin folder the Windows build copied libcrypto from")
    ap.add_argument("--mdk-bin", default=DEFAULT_MDK_BIN,
                    help="the mdk-sdk bin/x64 folder fvp extracted the pinned archive into")
    ap.add_argument("--build", type=int, default=0,
                    help="quick patch N (APP_BUILD): the statement covers the hollow-X.Y.Z-bN-* files")
    ap.add_argument("--no-box", action="store_true",
                    help="this release has no storage box tarballs (without it, missing ones stop a release)")
    args = ap.parse_args(argv)
    if not 0 <= args.build <= 9999:
        raise SystemExit("--build must be 0 to 9999, like the manifest's")
    if len(args.version.split(".")) != 3 or not all(p.isdigit() for p in args.version.split(".")):
        raise SystemExit("version must be three numeric parts, like the manifest's")
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    doc = statement(args.version, args.artifact_dir, args.host, now, args.openssl_bin, args.build, args.mdk_bin,
                    args.no_box)
    out = os.path.join(args.artifact_dir, "hollow-%s.provenance.json" % release_tag(args.version, args.build))
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        json.dump(doc, f, indent=2)
        f.write("\n")
    print("wrote %s (%d subjects, commit %s%s)" % (
        out, len(doc["subject"]), doc["predicate"]["buildDefinition"]["externalParameters"]["source"]["commit"][:12],
        " + uncommitted changes" if "uncommittedDiffSha256" in doc["predicate"]["buildDefinition"]["externalParameters"]["source"] else ""))


if __name__ == "__main__":
    main(sys.argv[1:])
