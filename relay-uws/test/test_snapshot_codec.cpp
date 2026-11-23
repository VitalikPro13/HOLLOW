// Unit tests for the restart snapshot codec (src/snapshot_codec.h): what the
// relay hands to systemd's fd store on SIGTERM and reads back on start.
//
// The property that matters is "exactly one snapshot or nothing": a round trip
// is byte-for-byte faithful, and every truncation, every bad byte and every
// foreign version is refused outright, because a partial restore would look
// like a relay that silently lost messages.
//
// Build + run from relay-uws/test (no uWebSockets, no libsodium):
//   g++ -std=c++17 -I../src test_snapshot_codec.cpp -o test_snapshot_codec && ./test_snapshot_codec

#include "snapshot_codec.h"

#include <cstdio>
#include <string>

static int failures = 0;

static void check(const std::string& label, bool ok) {
    if (ok) {
        printf("  ok   %s\n", label.c_str());
    } else {
        printf("  FAIL %s\n", label.c_str());
        failures++;
    }
}

// A literal with its embedded NULs.
template <size_t N>
static std::string bytes_of(const char (&s)[N]) {
    return std::string(s, N - 1);
}

static snapshot::Data sample() {
    snapshot::Data d;
    snapshot::DmQueue q;
    q.target = "12D3KooWTargetOne";
    q.frames.push_back({"dmroom", std::string("\x06\x00" "binary" "\x00" "frame", 14), "12D3KooWSenderA", 120, false, false, 7, 101});
    q.frames.push_back({"dmroom", "img", "12D3KooWSenderB", 3600, true, false, 9, 102});
    q.frames.push_back({"srv:abc", "chan", "12D3KooWSenderA", 0, false, true, 11, 101});
    d.dm.push_back(q);
    snapshot::DmQueue q2;
    q2.target = "12D3KooWTargetTwo";
    q2.frames.push_back({"dmroom2", std::string(1000, 'x'), "12D3KooWSenderB", 42, false, false, 8, 1ull << 63});
    d.dm.push_back(q2);

    d.optin.push_back({"12D3KooWTargetOne", 259200});
    d.optin.push_back({"12D3KooWTargetTwo", 3600});

    snapshot::Topic t;
    t.key = std::string("srv:abc\0general", 15);
    t.accepting = false;
    t.retention_secs = 86400;
    t.registered_age_secs = 5;
    t.frames.push_back({"f1", "12D3KooWSenderA", 10, 6, 3600, 103});
    t.frames.push_back({"f2", "12D3KooWSenderB", 20, 10, 86400, 104});
    t.share = 105;
    d.topics.push_back(t);
    snapshot::Topic empty;
    empty.key = std::string("srv:abc\0quiet", 13);
    empty.retention_secs = 3600;
    d.topics.push_back(empty);

    d.push_tokens.push_back({"12D3KooWTargetOne", "fcm-token-xyz", "android"});
    d.push_tokens.push_back({"12D3KooWTargetTwo", "apns-token", "ios"});

    snapshot::PushPref p;
    p.peer = "12D3KooWTargetOne";
    snapshot::ServerPref s;
    s.server = "srv:abc";
    s.level = "mentions";
    s.channels.push_back({"general", "all"});
    s.channels.push_back({"noisy", "nothing"});
    p.servers.push_back(s);
    d.push_prefs.push_back(p);

    d.kills.push_back({"12D3KooWTargetOne", "12D3KooWSenderA", "Y2lwaGVy", 1757000000000, 900, 106});
    d.kills.push_back({"12D3KooWTargetTwo", "12D3KooWSenderA", std::string(2048, 'k'), 1757000001000, 0, 107, true});

    d.marks.push_back({"12D3KooWMasterOne", 7, 108});
    d.marks.push_back({"12D3KooWMasterTwo", 1ull << 40, 109});
    d.locks.push_back({"0123456789abcdef0123456789abcdef|12D3KooWOwner", R"([{"n":1,"door":"d","change":"c","sig":"s","owner":"o"}])", 110});
    d.locks.push_back({"8ef8bc89d3891dca86ff72c6783e396351aed5ba", "[]", 111});
    d.registrations.push_back({"12D3KooWTargetOne", 112});
    d.registrations.push_back({"12D3KooWTargetTwo", 113});
    d.rosters.push_back({"12D3KooWMasterOne", R"({"master":"12D3KooWMasterOne","r_pub":""})", 114, {}});
    d.rosters.push_back({"12D3KooWMasterTwo", std::string(3000, 'r'), 1ull << 62,
                         {{"12D3KooWWaiting", 604800}, {"12D3KooWJustAsked", 0}}});

    // Two sessions sharing one fan-out buffer, one ring holding a run of tombstones.
    d.buffers.push_back(bytes_of("\x05srv\0" "12D3KooWSenderA\0" "fanout"));
    d.buffers.push_back(bytes_of("\x06" "dmroom\0" "12D3KooWSenderB\0" "dm"));
    d.buffers.push_back(R"({"type":"lock_chain","server":"x"})");
    snapshot::SessionRec a;
    a.sid = "00112233445566778899aabbccddeeff";
    a.peer_id = "12D3KooWTargetOne";
    a.share = 115;
    a.inactive = true;
    a.in_h = 41;
    a.rooms = {{"inbox:12D3KooWMasterOne", true}, {"srv", false}};
    a.subscriptions = {{"srv", {"general", "random"}}, {"other", {}}};
    a.has_nickname = true;
    a.nickname = {"vitalik_7", 1790000600, "12D3KooWMasterOne", true, "CAESIA==", 1790000000000, "c2ln"};
    a.has_link_code = true;
    a.link_code = {"AB12CD", 1790000300};
    a.sent = 9;
    a.acked = 3;
    a.frames.push_back({4, 0, 0, true, 116, 0, "", 50});
    a.frames.push_back({7, 3, 0, true, 0, 0, "", 0});
    a.frames.push_back({8, 0, 1, true, 117, 1, "dmroom", 61});
    a.frames.push_back({9, 0, 2, false, 118, 0, "", 62});
    a.presence_v = 2;
    d.sessions.push_back(a);
    snapshot::SessionRec b;
    b.sid = "ffeeddccbbaa99887766554433221100";
    b.peer_id = "12D3KooWTargetTwo";
    b.sent = 2;
    b.acked = 1;
    b.frames.push_back({2, 0, 0, true, 116, 0, "", 51});
    b.presence_v = 1;
    d.sessions.push_back(b);
    snapshot::SessionRec c;
    c.sid = "0123456789abcdef0123456789abcdef";
    c.peer_id = "12D3KooWEmptyRing";
    c.sent = 5;
    c.acked = 5;
    d.sessions.push_back(c);
    d.report_key = std::string("\x00report\x00key", 11) + std::string(21, '\x5a');
    d.report_shares = {{std::string(64, 'a'), 77}, {std::string(64, 'b'), 0xfedcba9876543210ull}};
    d.deny_servers = {"3f2a0b1c2d3e4f5061728394a5b6c7d8e9f00112", "conf:00112233445566778899aabbccddeeff"};
    d.deny_identities = {"12D3KooWMasterTwo"};
    d.deny_networks = {"198.51.100.4", "2001:db8:1:2::/64"};
    d.deny_learned = {{"12D3KooWMasterTwo", {"12D3KooWOldDevice", "12D3KooWNewDevice"}}};
    return d;
}

// A byte-exact VERSION 1 snapshot, written by the encoder before `kills`
// existed. It is what a relay restarting onto this build takes back from the
// fd store, so it has to keep decoding.
// 358 bytes, VERSION 1
static const unsigned char V1_FIXTURE[] = {
    0x48, 0x52, 0x53, 0x4e, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57,
    0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x54, 0x61, 0x72, 0x67, 0x65,
    0x74, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x64, 0x6d, 0x72,
    0x6f, 0x6f, 0x6d, 0x05, 0x00, 0x00, 0x00, 0x06, 0x00, 0x70, 0x61, 0x79,
    0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57,
    0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x53, 0x65, 0x6e, 0x64, 0x65,
    0x72, 0x3c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x31,
    0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75,
    0x72, 0x65, 0x54, 0x61, 0x72, 0x67, 0x65, 0x74, 0x10, 0x0e, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00,
    0x73, 0x72, 0x76, 0x3a, 0x66, 0x69, 0x78, 0x00, 0x67, 0x65, 0x6e, 0x65,
    0x72, 0x61, 0x6c, 0x01, 0x80, 0x51, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
    0x72, 0x69, 0x6e, 0x67, 0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33,
    0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x53,
    0x65, 0x6e, 0x64, 0x65, 0x72, 0x1e, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00,
    0x00, 0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78,
    0x74, 0x75, 0x72, 0x65, 0x54, 0x61, 0x72, 0x67, 0x65, 0x74, 0x0b, 0x00,
    0x00, 0x00, 0x66, 0x63, 0x6d, 0x2d, 0x66, 0x69, 0x78, 0x74, 0x75, 0x72,
    0x65, 0x07, 0x00, 0x00, 0x00, 0x61, 0x6e, 0x64, 0x72, 0x6f, 0x69, 0x64,
    0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33,
    0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x54,
    0x61, 0x72, 0x67, 0x65, 0x74, 0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00,
    0x00, 0x73, 0x72, 0x76, 0x3a, 0x66, 0x69, 0x78, 0x08, 0x00, 0x00, 0x00,
    0x6d, 0x65, 0x6e, 0x74, 0x69, 0x6f, 0x6e, 0x73, 0x01, 0x00, 0x00, 0x00,
    0x07, 0x00, 0x00, 0x00, 0x67, 0x65, 0x6e, 0x65, 0x72, 0x61, 0x6c, 0x03,
    0x00, 0x00, 0x00, 0x61, 0x6c, 0x6c, 0x48, 0x52, 0x53, 0x45,
};

// A byte-exact VERSION 2 snapshot, written by the encoder before `marks` existed.
// 226 bytes, VERSION 2
static const unsigned char V2_FIXTURE[] = {
    0x48, 0x52, 0x53, 0x4e, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57,
    0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x54, 0x61, 0x72, 0x67, 0x65,
    0x74, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x64, 0x6d, 0x72,
    0x6f, 0x6f, 0x6d, 0x05, 0x00, 0x00, 0x00, 0x06, 0x00, 0x70, 0x61, 0x79,
    0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57,
    0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x53, 0x65, 0x6e, 0x64, 0x65,
    0x72, 0x3c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x31,
    0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75,
    0x72, 0x65, 0x54, 0x61, 0x72, 0x67, 0x65, 0x74, 0x10, 0x0e, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00,
    0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74,
    0x75, 0x72, 0x65, 0x54, 0x61, 0x72, 0x67, 0x65, 0x74, 0x15, 0x00, 0x00,
    0x00, 0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78,
    0x74, 0x75, 0x72, 0x65, 0x53, 0x65, 0x6e, 0x64, 0x65, 0x72, 0x04, 0x00,
    0x00, 0x00, 0x62, 0x32, 0x73, 0x3d, 0x00, 0x62, 0x5c, 0x15, 0x99, 0x01,
    0x00, 0x00, 0x1e, 0x00, 0x00, 0x00, 0x48, 0x52, 0x53, 0x45,
};

// The same state, as this build models it.
static snapshot::Data v2_sample() {
    snapshot::Data d;
    snapshot::DmQueue q;
    q.target = "12D3KooWFixtureTarget";
    q.frames.push_back({"dmroom", std::string("\x06\x00pay", 5), "12D3KooWFixtureSender", 60, false, false, 3});
    d.dm.push_back(q);
    d.optin.push_back({"12D3KooWFixtureTarget", 3600});
    d.kills.push_back({"12D3KooWFixtureTarget", "12D3KooWFixtureSender", "b2s=", 1757000000000, 30});
    return d;
}

// The same state, as this build models it.
static snapshot::Data v1_sample() {
    snapshot::Data d;
    snapshot::DmQueue q;
    q.target = "12D3KooWFixtureTarget";
    q.frames.push_back({"dmroom", std::string("\x06\x00pay", 5), "12D3KooWFixtureSender", 60, false, false, 3});
    d.dm.push_back(q);
    d.optin.push_back({"12D3KooWFixtureTarget", 3600});
    snapshot::Topic t;
    t.key = std::string("srv:fix\0general", 15);
    t.accepting = true;
    t.retention_secs = 86400;
    t.registered_age_secs = 12;
    t.frames.push_back({"ring", "12D3KooWFixtureSender", 30, 4});
    d.topics.push_back(t);
    d.push_tokens.push_back({"12D3KooWFixtureTarget", "fcm-fixture", "android"});
    snapshot::PushPref p;
    p.peer = "12D3KooWFixtureTarget";
    snapshot::ServerPref s;
    s.server = "srv:fix";
    s.level = "mentions";
    s.channels.push_back({"general", "all"});
    p.servers.push_back(s);
    d.push_prefs.push_back(p);
    return d;
}

// A byte-exact VERSION 12 snapshot: one DM frame and the denylist with one learned device.
// Pinned so a change to the section's layout shows here before a deploy hands it over.
// 322 bytes, VERSION 12
static const unsigned char V12_FIXTURE[] = {
    0x48, 0x52, 0x53, 0x4e, 0x0c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00,
    0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x54,
    0x61, 0x72, 0x67, 0x65, 0x74, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x64, 0x6d, 0x72,
    0x6f, 0x6f, 0x6d, 0x05, 0x00, 0x00, 0x00, 0x06, 0x00, 0x70, 0x61, 0x79, 0x15, 0x00, 0x00, 0x00,
    0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x53,
    0x65, 0x6e, 0x64, 0x65, 0x72, 0x3c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x28, 0x00, 0x00, 0x00, 0x33, 0x66, 0x32, 0x61, 0x30,
    0x62, 0x31, 0x63, 0x32, 0x64, 0x33, 0x65, 0x34, 0x66, 0x35, 0x30, 0x36, 0x31, 0x37, 0x32, 0x38,
    0x33, 0x39, 0x34, 0x61, 0x35, 0x62, 0x36, 0x63, 0x37, 0x64, 0x38, 0x65, 0x39, 0x66, 0x30, 0x30,
    0x31, 0x31, 0x32, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33, 0x4b,
    0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x4d, 0x61, 0x73, 0x74, 0x65, 0x72,
    0x01, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x31, 0x39, 0x38, 0x2e, 0x35, 0x31, 0x2e, 0x31,
    0x30, 0x30, 0x2e, 0x34, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33,
    0x4b, 0x6f, 0x6f, 0x57, 0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x4d, 0x61, 0x73, 0x74, 0x65,
    0x72, 0x01, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x31, 0x32, 0x44, 0x33, 0x4b, 0x6f, 0x6f,
    0x57, 0x46, 0x69, 0x78, 0x74, 0x75, 0x72, 0x65, 0x44, 0x65, 0x76, 0x69, 0x63, 0x65, 0x48, 0x52,
    0x53, 0x45
};

static snapshot::Data v12_sample() {
    snapshot::Data d;
    snapshot::DmQueue q;
    q.target = "12D3KooWFixtureTarget";
    q.frames.push_back({"dmroom", std::string("\x06\x00pay", 5), "12D3KooWFixtureSender", 60, false, false, 3, 9});
    d.dm.push_back(q);
    d.deny_servers = {"3f2a0b1c2d3e4f5061728394a5b6c7d8e9f00112"};
    d.deny_identities = {"12D3KooWFixtureMaster"};
    d.deny_networks = {"198.51.100.4"};
    d.deny_learned = {{"12D3KooWFixtureMaster", {"12D3KooWFixtureDevice"}}};
    return d;
}

static bool same(const snapshot::Data& a, const snapshot::Data& b) {
    if (a.deny_servers != b.deny_servers || a.deny_identities != b.deny_identities ||
        a.deny_networks != b.deny_networks || a.deny_learned != b.deny_learned) {
        return false;
    }
    if (a.report_key != b.report_key) return false;
    if (a.report_shares != b.report_shares) return false;
    if (a.dm.size() != b.dm.size()) return false;
    for (size_t i = 0; i < a.dm.size(); i++) {
        if (a.dm[i].target != b.dm[i].target) return false;
        if (a.dm[i].frames.size() != b.dm[i].frames.size()) return false;
        for (size_t j = 0; j < a.dm[i].frames.size(); j++) {
            const auto& x = a.dm[i].frames[j];
            const auto& y = b.dm[i].frames[j];
            if (x.room != y.room || x.frame != y.frame || x.sender != y.sender ||
                x.age_secs != y.age_secs || x.is_image != y.is_image ||
                x.is_channel != y.is_channel || x.seq != y.seq || x.share != y.share) return false;
        }
    }
    if (a.optin.size() != b.optin.size()) return false;
    for (size_t i = 0; i < a.optin.size(); i++) {
        if (a.optin[i].peer != b.optin[i].peer || a.optin[i].retention_secs != b.optin[i].retention_secs) return false;
    }
    if (a.topics.size() != b.topics.size()) return false;
    for (size_t i = 0; i < a.topics.size(); i++) {
        const auto& x = a.topics[i];
        const auto& y = b.topics[i];
        if (x.key != y.key || x.accepting != y.accepting || x.retention_secs != y.retention_secs ||
            x.registered_age_secs != y.registered_age_secs || x.frames.size() != y.frames.size() ||
            x.share != y.share) return false;
        for (size_t j = 0; j < x.frames.size(); j++) {
            if (x.frames[j].frame != y.frames[j].frame || x.frames[j].sender != y.frames[j].sender ||
                x.frames[j].age_secs != y.frames[j].age_secs || x.frames[j].seq != y.frames[j].seq ||
                x.frames[j].retention_secs != y.frames[j].retention_secs ||
                x.frames[j].share != y.frames[j].share) return false;
        }
    }
    if (a.push_tokens.size() != b.push_tokens.size()) return false;
    for (size_t i = 0; i < a.push_tokens.size(); i++) {
        if (a.push_tokens[i].peer != b.push_tokens[i].peer || a.push_tokens[i].token != b.push_tokens[i].token ||
            a.push_tokens[i].platform != b.push_tokens[i].platform) return false;
    }
    if (a.push_prefs.size() != b.push_prefs.size()) return false;
    for (size_t i = 0; i < a.push_prefs.size(); i++) {
        const auto& x = a.push_prefs[i];
        const auto& y = b.push_prefs[i];
        if (x.peer != y.peer || x.servers.size() != y.servers.size()) return false;
        for (size_t j = 0; j < x.servers.size(); j++) {
            if (x.servers[j].server != y.servers[j].server || x.servers[j].level != y.servers[j].level ||
                x.servers[j].channels.size() != y.servers[j].channels.size()) return false;
            for (size_t k = 0; k < x.servers[j].channels.size(); k++) {
                if (x.servers[j].channels[k].channel != y.servers[j].channels[k].channel ||
                    x.servers[j].channels[k].level != y.servers[j].channels[k].level) return false;
            }
        }
    }
    if (a.kills.size() != b.kills.size()) return false;
    for (size_t i = 0; i < a.kills.size(); i++) {
        const auto& x = a.kills[i];
        const auto& y = b.kills[i];
        if (x.target != y.target || x.issuer != y.issuer || x.blob != y.blob ||
            x.issued_at_ms != y.issued_at_ms || x.age_secs != y.age_secs || x.share != y.share ||
            x.proven != y.proven) return false;
    }
    if (a.marks.size() != b.marks.size()) return false;
    for (size_t i = 0; i < a.marks.size(); i++) {
        if (a.marks[i].master != b.marks[i].master || a.marks[i].version != b.marks[i].version ||
            a.marks[i].share != b.marks[i].share) return false;
    }
    if (a.locks.size() != b.locks.size()) return false;
    for (size_t i = 0; i < a.locks.size(); i++) {
        if (a.locks[i].key != b.locks[i].key || a.locks[i].links_json != b.locks[i].links_json ||
            a.locks[i].share != b.locks[i].share) return false;
    }
    if (a.registrations.size() != b.registrations.size()) return false;
    for (size_t i = 0; i < a.registrations.size(); i++) {
        if (a.registrations[i].peer != b.registrations[i].peer ||
            a.registrations[i].share != b.registrations[i].share) return false;
    }
    if (a.rosters.size() != b.rosters.size()) return false;
    for (size_t i = 0; i < a.rosters.size(); i++) {
        const auto& x = a.rosters[i];
        const auto& y = b.rosters[i];
        if (x.master != y.master || x.json != y.json || x.share != y.share || x.seen.size() != y.seen.size()) {
            return false;
        }
        for (size_t j = 0; j < x.seen.size(); j++) {
            if (x.seen[j].device != y.seen[j].device || x.seen[j].age_secs != y.seen[j].age_secs) return false;
        }
    }
    if (a.buffers != b.buffers || a.sessions.size() != b.sessions.size()) return false;
    for (size_t i = 0; i < a.sessions.size(); i++) {
        const auto& x = a.sessions[i];
        const auto& y = b.sessions[i];
        if (x.sid != y.sid || x.peer_id != y.peer_id || x.share != y.share || x.inactive != y.inactive ||
            x.in_h != y.in_h || x.rooms != y.rooms || x.subscriptions != y.subscriptions ||
            x.has_nickname != y.has_nickname || x.has_link_code != y.has_link_code || x.sent != y.sent ||
            x.acked != y.acked || x.frames.size() != y.frames.size() || x.presence_v != y.presence_v) {
            return false;
        }
        const auto& n = x.nickname;
        const auto& m = y.nickname;
        if (x.has_nickname && (n.nickname != m.nickname || n.expiry_unix != m.expiry_unix || n.master != m.master ||
                               n.has_proof != m.has_proof || n.master_key != m.master_key || n.ts_ms != m.ts_ms ||
                               n.sig != m.sig)) {
            return false;
        }
        if (x.has_link_code &&
            (x.link_code.code != y.link_code.code || x.link_code.expiry_unix != y.link_code.expiry_unix)) {
            return false;
        }
        for (size_t j = 0; j < x.frames.size(); j++) {
            const auto& f = x.frames[j];
            const auto& g = y.frames[j];
            if (f.seq != g.seq || f.gap != g.gap || f.buffer != g.buffer || f.binary != g.binary ||
                f.share != g.share || f.kind != g.kind || f.room != g.room || f.budget_seq != g.budget_seq) {
                return false;
            }
        }
    }
    return true;
}

// The bytes of the v13 presence section, the last before the end tag.
static size_t presence_bytes(const snapshot::Data& d) { return 4 + d.sessions.size(); }

// `d` without what v13 added, as a v12 build held it.
static snapshot::Data without_presence(snapshot::Data d) {
    for (auto& s : d.sessions) s.presence_v = 0;
    return d;
}

// The bytes of the v12 denylist section and the v13 presence section after it.
static size_t deny_bytes(const snapshot::Data& d) {
    size_t n = 4 + presence_bytes(d);
    for (const auto* list : {&d.deny_servers, &d.deny_identities, &d.deny_networks}) {
        n += 4;
        for (const auto& e : *list) n += 4 + e.size();
    }
    for (const auto& [master, devices] : d.deny_learned) {
        n += 4 + master.size() + 4;
        for (const auto& dev : devices) n += 4 + dev.size();
    }
    return n;
}

// `d` without what v12 added, as a v11 build held it.
static snapshot::Data without_deny(snapshot::Data d) {
    d = without_presence(std::move(d));
    d.deny_servers.clear();
    d.deny_identities.clear();
    d.deny_networks.clear();
    d.deny_learned.clear();
    return d;
}

// The bytes of the v11 report shares and the v12 denylist after them.
static size_t report_shares_bytes(const snapshot::Data& d) {
    size_t n = 4;
    for (const auto& [key, share] : d.report_shares) n += 4 + key.size() + 8;
    return n + deny_bytes(d);
}

// The bytes of the v9 `buffers` and `sessions` sections and the v10 report key and v11
// report shares after them.
static size_t sessions_bytes(const snapshot::Data& d) {
    size_t n = 4 + 4 + d.report_key.size() + report_shares_bytes(d);
    for (const auto& b : d.buffers) n += 4 + b.size();
    n += 4;
    for (const auto& s : d.sessions) n += 4 + snapshot::detail::encode_session(s).size();
    return n;
}

// `d` without what v9 added, as a v8 build held it.
static snapshot::Data without_sessions(snapshot::Data d) {
    d = without_deny(std::move(d));
    d.report_key.clear();
    d.report_shares.clear();
    d.buffers.clear();
    d.sessions.clear();
    return d;
}

// The bytes of the `ring_meta` section this build writes for `d`.
static size_t ring_meta_bytes(const snapshot::Data& d) {
    size_t n = 4;
    for (const auto& t : d.topics) n += 4 + 8 * t.frames.size();
    return n;
}

// The bytes of the v6 `shares` section.
static size_t shares_bytes(const snapshot::Data& d) {
    size_t n = 8 * (d.dm_frames() + d.topics.size() + d.topic_frames() + d.kills.size() + d.marks.size() +
                    d.locks.size());
    n += 4;
    for (const auto& r : d.registrations) n += 4 + r.peer.size() + 8;
    return n;
}

// The bytes of the v7 `rosters` section.
static size_t rosters_bytes(const snapshot::Data& d) {
    size_t n = 4;
    for (const auto& r : d.rosters) {
        n += 4 + r.master.size() + 4 + r.json.size() + 8 + 4;
        for (const auto& s : r.seen) n += 4 + s.device.size() + 4;
    }
    return n;
}

// The bytes of the v8 `proven` section.
static size_t proven_bytes(const snapshot::Data& d) { return d.kills.size(); }

// `d` without what v8 and v9 added, as a v7 build held it.
static snapshot::Data without_proven(snapshot::Data d) {
    d = without_sessions(std::move(d));
    for (auto& k : d.kills) k.proven = false;
    return d;
}

// `d` without what v7 and v8 added, as a v6 build held it.
static snapshot::Data without_rosters(snapshot::Data d) {
    d = without_proven(std::move(d));
    d.rosters.clear();
    return d;
}

// `d` without what v6 and v7 added, as a v5 build held it.
static snapshot::Data without_shares(snapshot::Data d) {
    d = without_rosters(std::move(d));
    for (auto& q : d.dm) {
        for (auto& f : q.frames) f.share = snapshot::NO_SHARE;
    }
    for (auto& t : d.topics) {
        t.share = snapshot::NO_SHARE;
        for (auto& f : t.frames) f.share = snapshot::NO_SHARE;
    }
    for (auto& k : d.kills) k.share = snapshot::NO_SHARE;
    for (auto& m : d.marks) m.share = snapshot::NO_SHARE;
    for (auto& l : d.locks) l.share = snapshot::NO_SHARE;
    d.registrations.clear();
    return d;
}

// `d` without what v5 and v6 added, as a v4 build held it.
static snapshot::Data without_ring_meta(snapshot::Data d) {
    d = without_shares(std::move(d));
    for (auto& t : d.topics) {
        for (auto& f : t.frames) f.retention_secs = 0;
    }
    return d;
}

// The snapshot a v5 build writes for `d`: this build's bytes up to the ring
// metadata, then v5's form of it, which carried each ring's owner binding.
static std::string as_v5(const snapshot::Data& d, const std::string& owner) {
    std::string bytes = snapshot::encode(d);
    snapshot::detail::Writer w;
    w.out = bytes.substr(0, bytes.size() - 4 - sessions_bytes(d) - proven_bytes(d) - rosters_bytes(d) -
                                shares_bytes(d) - ring_meta_bytes(d));
    w.out[4] = 5;
    w.count(d.topics.size());
    for (const auto& t : d.topics) {
        w.str(owner);
        w.count(t.frames.size());
        for (const auto& f : t.frames) w.i64(f.retention_secs);
    }
    w.out.append("HRSE", 4);
    return w.out;
}

int main() {
    printf("snapshot codec\n");

    // Round trip: everything comes back, including embedded NULs and the
    // empty ring.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        snapshot::Data out;
        check("decode succeeds", snapshot::decode(bytes, out));
        check("round trip is faithful", same(in, out));
        check("frame counts", out.dm_frames() == 4 && out.topic_frames() == 2);
        check("kill entries survive", out.kills.size() == 2 &&
                                      out.kills[0].blob == "Y2lwaGVy" &&
                                      out.kills[0].issuer == "12D3KooWSenderA" &&
                                      out.kills[1].blob.size() == 2048 &&
                                      out.kills[1].issued_at_ms == 1757000001000);
        check("a proven kill stays proven", out.kills[1].proven && !out.kills[0].proven);
        check("device-list marks survive, in order", out.marks.size() == 2 &&
                                                     out.marks[0].master == "12D3KooWMasterOne" &&
                                                     out.marks[1].version == (1ull << 40));
        check("join lock chains survive, in order", out.locks.size() == 2 &&
                                                   out.locks[0].key == "0123456789abcdef0123456789abcdef|12D3KooWOwner" &&
                                                   out.locks[1].links_json == "[]");
        check("frame retentions survive", out.topics[0].frames[0].retention_secs == 3600 &&
                                          out.topics[0].frames[1].retention_secs == 86400);
        check("every entry keeps its share", out.dm[1].frames[0].share == (1ull << 63) &&
                                             out.topics[0].share == 105 && out.kills[1].share == 107 &&
                                             out.marks[1].share == 109 && out.locks[1].share == 111 &&
                                             out.registrations[1].share == 113 &&
                                             out.rosters[1].share == (1ull << 62));
        check("rosters survive with their first sights, in order",
              out.rosters.size() == 2 && out.rosters[0].master == "12D3KooWMasterOne" &&
              out.rosters[1].json.size() == 3000 && out.rosters[1].seen.size() == 2 &&
              out.rosters[1].seen[0].age_secs == 604800);
        check("re-encode is byte-identical", snapshot::encode(out) == bytes);
        check("every session survives, none dropped", out.sessions.size() == 3 && out.sessions_dropped == 0);
        check("a shared fan-out buffer is written once", out.buffers.size() == 3 &&
                                                             out.sessions[0].frames[0].buffer == 0 &&
                                                             out.sessions[1].frames[0].buffer == 0);
        check("a ring keeps its tombstone run and its counters",
              out.sessions[0].sent == 9 && out.sessions[0].acked == 3 && out.sessions[0].frames[1].gap == 3 &&
                  out.sessions[0].frames[1].seq == 7 && out.ring_frames() == 4);
        check("owner flags, subscriptions and the wildcard survive",
              out.sessions[0].rooms[0].second && !out.sessions[0].rooms[1].second &&
                  out.sessions[0].subscriptions[0].second.size() == 2 && out.sessions[0].subscriptions[1].second.empty());
        check("the nickname with its proof and the link code survive",
              out.sessions[0].has_nickname && out.sessions[0].nickname.has_proof &&
                  out.sessions[0].nickname.sig == "c2ln" && out.sessions[0].link_code.code == "AB12CD" &&
                  !out.sessions[1].has_nickname && !out.sessions[1].has_link_code);
        check("a frame keeps its kind, room, binary flag and share",
              out.sessions[0].frames[2].kind == 1 && out.sessions[0].frames[2].room == "dmroom" &&
                  !out.sessions[0].frames[3].binary && out.sessions[0].frames[3].share == 118);
        check("each session keeps the presence version its socket fixed",
              out.sessions[0].presence_v == 2 && out.sessions[1].presence_v == 1 && out.sessions[2].presence_v == 0);
    }

    // The relay that refuses apps before 0.14 takes back what the v12 build running before
    // it handed over: the same bytes, less the presence versions, under version 12. Its
    // sessions come back with none, so such a relay resumes none of them (old_clients.h).
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        std::string v12 = bytes.substr(0, bytes.size() - 4 - presence_bytes(in)) + bytes.substr(bytes.size() - 4);
        v12[4] = 12;
        snapshot::Data out;
        check("a v12 snapshot decodes under this reader", snapshot::decode(v12, out));
        check("and its sessions carry no presence version", out.sessions.size() == 3 &&
                                                               same(without_presence(in), out));
        std::string short_count = bytes;
        short_count[bytes.size() - 4 - presence_bytes(in)] = 2;
        check("a presence count other than the records' is refused", !snapshot::decode(short_count, out));
        std::string cut = bytes.substr(0, bytes.size() - 5) + bytes.substr(bytes.size() - 4);
        check("a presence section cut short is refused", !snapshot::decode(cut, out));
    }

    // The relay that holds sessions takes back what the v8 build running before it
    // handed over: the same bytes, less the sessions, under version 8.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        std::string v8 = bytes.substr(0, bytes.size() - 4 - sessions_bytes(in)) + bytes.substr(bytes.size() - 4);
        v8[4] = 8;
        snapshot::Data out;
        check("a v8 snapshot decodes under this reader", snapshot::decode(v8, out));
        check("and carries no sessions", out.sessions.empty() && out.buffers.empty() &&
                                             same(without_sessions(in), out));
    }

    // The relay that keeps its report key off the disk takes back what the v9 build
    // running before it handed over: the same bytes, less the key, under version 9.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        std::string v9 = bytes.substr(0, bytes.size() - 4 - 4 - in.report_key.size() - report_shares_bytes(in)) +
                         bytes.substr(bytes.size() - 4);
        v9[4] = 9;
        snapshot::Data out;
        check("a v9 snapshot decodes under this reader", snapshot::decode(v9, out));
        snapshot::Data no_key = without_deny(in);
        no_key.report_key.clear();
        no_key.report_shares.clear();
        check("and carries no report key", out.report_key.empty() && same(no_key, out));
    }

    // The relay that charges reports to address shares takes back what the v10 build
    // running before it handed over: the same bytes, less the shares, under version 10.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        check("a snapshot carries each report's share", [&] {
            snapshot::Data out;
            return snapshot::decode(bytes, out) && out.report_shares == in.report_shares;
        }());
        std::string v10 = bytes.substr(0, bytes.size() - 4 - report_shares_bytes(in)) + bytes.substr(bytes.size() - 4);
        v10[4] = 10;
        snapshot::Data out;
        check("a v10 snapshot decodes under this reader", snapshot::decode(v10, out));
        snapshot::Data no_shares = without_deny(in);
        no_shares.report_shares.clear();
        check("and carries no report shares", out.report_shares.empty() && same(no_shares, out));
        const size_t shares_end = bytes.size() - 4 - deny_bytes(in);
        std::string cut = bytes.substr(0, shares_end - 8) + bytes.substr(shares_end);
        check("a report share cut short is refused", !snapshot::decode(cut, out));
    }

    // The relay that carries the denylist takes back what the v11 build running before it
    // handed over: the same bytes, less the list, under version 11. A rollback the other
    // way drops the whole v12 snapshot (a newer version is refused), as the deploy notes say.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        snapshot::Data out;
        check("a snapshot carries the denylist and the learned devices",
              snapshot::decode(bytes, out) && out.has_deny && same(in, out) &&
                  out.deny_learned[0].second == std::vector<std::string>{"12D3KooWOldDevice", "12D3KooWNewDevice"});
        std::string v11 = bytes.substr(0, bytes.size() - 4 - deny_bytes(in)) + bytes.substr(bytes.size() - 4);
        v11[4] = 11;
        snapshot::Data old;
        check("a v11 snapshot decodes under this reader", snapshot::decode(v11, old));
        check("and carries no list, so the file alone decides", !old.has_deny && same(without_deny(in), old));
        bool cuts_refused = true;
        for (size_t k = 1; k <= deny_bytes(in); k++) {
            std::string cut = bytes.substr(0, bytes.size() - 4 - k) + bytes.substr(bytes.size() - 4);
            snapshot::Data o;
            cuts_refused = cuts_refused && !snapshot::decode(cut, o);
        }
        check("a denylist section cut anywhere is refused", cuts_refused);
        snapshot::Data none;
        check("an empty list is carried as a list", snapshot::decode(snapshot::encode(snapshot::Data{}), none) &&
                                                       none.has_deny && none.deny_servers.empty());
    }

    // The report key is 32 bytes or absent; any other length is corruption.
    {
        snapshot::Data in = sample();
        snapshot::Data out;
        in.report_key.clear();
        check("a snapshot without a report key decodes", snapshot::decode(snapshot::encode(in), out) &&
                                                         out.report_key.empty());
        in.report_key = std::string(31, 'k');
        check("a report key of another length is refused", !snapshot::decode(snapshot::encode(in), out));
        in.report_key = std::string(33, 'k');
        check("a longer one too", !snapshot::decode(snapshot::encode(in), out));
    }

    // A session record that does not parse is dropped alone; the snapshot and every
    // other session stay.
    {
        snapshot::Data in = sample();
        const std::string good = snapshot::encode(in);
        const std::string rec = snapshot::detail::encode_session(in.sessions[0]);
        const size_t at = good.find(rec);
        auto with_record = [&](const std::string& replacement) {
            std::string out = good.substr(0, at - 4);
            snapshot::detail::Writer w;
            w.str(replacement);
            return out + w.out + good.substr(at + rec.size());
        };
        auto drops_first_alone = [&](const std::string& bytes) {
            snapshot::Data out;
            return snapshot::decode(bytes, out) && out.sessions_dropped == 1 && out.sessions.size() == 2 &&
                   out.sessions[0].peer_id == "12D3KooWTargetTwo" && out.dm_frames() == 4 && out.kills.size() == 2 &&
                   out.sessions[0].presence_v == 1 && out.sessions[1].presence_v == 0;
        };
        check("the record sits in the snapshot once", at != std::string::npos && at >= 4 &&
                                                          good.find(rec, at + 1) == std::string::npos);
        check("putting the record back gives the same snapshot", with_record(rec) == good);
        check("a truncated record is dropped alone", drops_first_alone(with_record(rec.substr(0, rec.size() - 3))));
        check("a record with bytes after it is dropped alone", drops_first_alone(with_record(rec + "x")));
        snapshot::SessionRec bad_buffer = in.sessions[0];
        bad_buffer.frames[0].buffer = 3;
        check("a record naming a buffer that is not there is dropped alone",
              drops_first_alone(with_record(snapshot::detail::encode_session(bad_buffer))));
        std::string bad_flag = rec;
        bad_flag[4 + in.sessions[0].sid.size() + 4 + in.sessions[0].peer_id.size() + 8] = 2;
        check("a record with a flag byte other than 0/1 is dropped alone", drops_first_alone(with_record(bad_flag)));
        check("an empty record is dropped alone", drops_first_alone(with_record("")));
    }

    // The relay that holds proven kill slots takes back what the v7 build running
    // before it handed over: the same bytes, less the flags, under version 7.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        std::string v7 = bytes.substr(0, bytes.size() - 4 - sessions_bytes(in) - proven_bytes(in)) +
                         bytes.substr(bytes.size() - 4);
        v7[4] = 7;
        snapshot::Data out;
        check("a v7 snapshot decodes under this reader", snapshot::decode(v7, out));
        check("and every kill comes back opaque", same(without_proven(in), out));
    }

    // The relay that holds rosters takes back what the v6 build running before it
    // handed over: the same bytes, less the rosters, under version 6.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        std::string v6 =
            bytes.substr(0, bytes.size() - 4 - sessions_bytes(in) - proven_bytes(in) - rosters_bytes(in)) +
            bytes.substr(bytes.size() - 4);
        v6[4] = 6;
        snapshot::Data out;
        check("a v6 snapshot decodes under this reader", snapshot::decode(v6, out));
        check("and carries no rosters", out.rosters.empty() && same(without_rosters(in), out));
    }

    // The relay that charges entries to shares takes back what the v5 build
    // running before it handed over, owner bindings and all, with no shares.
    {
        snapshot::Data in = sample();
        snapshot::Data out;
        check("a v5 snapshot decodes under this reader", snapshot::decode(as_v5(in, "12D3KooWOwner"), out));
        check("and carries its retentions but no shares", same(without_shares(in), out));
        check("a ring without an owner decodes too", snapshot::decode(as_v5(in, ""), out));
    }

    // What a v4 build handed over: the same bytes, less the ring metadata and the
    // shares, under version 4.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        size_t meta =
            ring_meta_bytes(in) + shares_bytes(in) + rosters_bytes(in) + proven_bytes(in) + sessions_bytes(in);
        std::string v4 = bytes.substr(0, bytes.size() - 4 - meta) + bytes.substr(bytes.size() - 4);
        v4[4] = 4;
        snapshot::Data out;
        check("a v4 snapshot decodes under this reader", snapshot::decode(v4, out));
        check("and its rings carry no owner or frame retention", same(without_ring_meta(in), out));
    }

    // The relay that introduces the join locks takes back what a v3 build handed
    // over: the same bytes, less the lock count and the ring metadata, under version 3.
    {
        snapshot::Data in = sample();
        in.locks.clear();
        std::string bytes = snapshot::encode(in);
        size_t meta =
            ring_meta_bytes(in) + shares_bytes(in) + rosters_bytes(in) + proven_bytes(in) + sessions_bytes(in);
        std::string v3 = bytes.substr(0, bytes.size() - 8 - meta) + bytes.substr(bytes.size() - 4);
        v3[4] = 3;
        snapshot::Data out;
        check("a v3 snapshot decodes under this reader", snapshot::decode(v3, out));
        check("and carries no join locks", out.locks.empty() && same(without_ring_meta(in), out));
    }

    // A ring_meta that does not match the rings it describes is corruption.
    {
        snapshot::Data in = sample();
        std::string bytes = snapshot::encode(in);
        size_t meta =
            ring_meta_bytes(in) + shares_bytes(in) + rosters_bytes(in) + proven_bytes(in) + sessions_bytes(in);
        std::string bad = bytes;
        bad[bytes.size() - 4 - meta] = 3;  // claims three rings where there are two
        snapshot::Data out;
        check("ring metadata for the wrong number of rings is refused", !snapshot::decode(bad, out));
    }

    // An empty relay is a valid snapshot too.
    {
        snapshot::Data in;
        std::string bytes = snapshot::encode(in);
        snapshot::Data out;
        check("empty snapshot decodes", snapshot::decode(bytes, out));
        check("empty snapshot is empty", out.dm.empty() && out.optin.empty() && out.topics.empty() &&
                                         out.push_tokens.empty() && out.push_prefs.empty() &&
                                         out.kills.empty() && out.marks.empty());
    }

    // Every proper prefix is refused and leaves `out` untouched.
    {
        std::string bytes = snapshot::encode(sample());
        bool all_refused = true;
        bool untouched = true;
        for (size_t n = 0; n < bytes.size(); n++) {
            snapshot::Data out;
            out.optin.push_back({"sentinel", 1});
            if (snapshot::decode(std::string_view(bytes).substr(0, n), out)) all_refused = false;
            if (out.optin.size() != 1 || out.optin[0].peer != "sentinel") untouched = false;
        }
        check("every truncation is refused", all_refused);
        check("a refused decode leaves the output untouched", untouched);
    }

    // Trailing bytes, a foreign version, a bad magic, a bad flag byte and an
    // impossible count are all refused.
    {
        std::string bytes = snapshot::encode(sample());
        snapshot::Data out;
        check("trailing garbage is refused", !snapshot::decode(bytes + "x", out));

        std::string wrong_version = bytes;
        wrong_version[4] = static_cast<char>(snapshot::VERSION + 1);
        check("a foreign version is refused", !snapshot::decode(wrong_version, out));

        std::string bad_magic = bytes;
        bad_magic[0] = 'X';
        check("a bad magic is refused", !snapshot::decode(bad_magic, out));

        // The first DM frame's is_image flag sits right after its age field;
        // locate it by searching for the sender that precedes the age.
        std::string bad_flag = bytes;
        size_t sender_at = bad_flag.find("12D3KooWSenderA");
        size_t flag_at = sender_at + std::string("12D3KooWSenderA").size() + 4;
        bad_flag[flag_at] = 2;
        check("a flag byte other than 0/1 is refused", !snapshot::decode(bad_flag, out));

        // Corrupt the top-level DM queue count to something larger than the
        // whole snapshot.
        std::string bad_count = bytes;
        bad_count[8] = static_cast<char>(0xff);
        bad_count[9] = static_cast<char>(0xff);
        bad_count[10] = static_cast<char>(0xff);
        bad_count[11] = static_cast<char>(0x7f);
        check("a count past the end is refused", !snapshot::decode(bad_count, out));
    }

    // A string length past the ceiling is refused before any allocation.
    {
        std::string bytes = snapshot::encode(sample());
        // First string is the first DM target: its length field is at offset 12.
        bytes[12] = static_cast<char>(0x01);
        bytes[13] = static_cast<char>(0x00);
        bytes[14] = static_cast<char>(0x00);
        bytes[15] = static_cast<char>(0x08);  // 128 MB + 1
        snapshot::Data out;
        check("a string past the ceiling is refused", !snapshot::decode(bytes, out));
    }

    // A snapshot written by the PREVIOUS build still restores, with no kills:
    // the deploy that introduces this version must not empty the buffers the
    // running relay hands over.
    {
        std::string_view v1(reinterpret_cast<const char*>(V1_FIXTURE), sizeof(V1_FIXTURE));
        snapshot::Data out;
        check("the v1 fixture decodes under this reader", snapshot::decode(v1, out));
        check("a v1 snapshot carries no kills", out.kills.empty());
        check("every other v1 field is unchanged", same(v1_sample(), out));

        std::string rewritten = snapshot::encode(out);
        snapshot::Data again;
        check("a restored v1 snapshot is written back at this version",
              rewritten != std::string(v1) && snapshot::decode(rewritten, again) &&
              same(v1_sample(), again));

        std::string zero_version(v1);
        zero_version[4] = 0;
        snapshot::Data untouched;
        check("a version below the floor is refused", !snapshot::decode(zero_version, untouched));
    }

    // I10: the relay that introduces the marks takes back what the previous
    // build handed over.
    {
        std::string_view v2(reinterpret_cast<const char*>(V2_FIXTURE), sizeof(V2_FIXTURE));
        snapshot::Data out;
        check("the v2 fixture decodes under this reader", snapshot::decode(v2, out));
        check("a v2 snapshot carries no marks", out.marks.empty());
        check("every v2 field is unchanged", same(v2_sample(), out));
    }

    // The v12 layout, byte for byte.
    {
        std::string_view v12(reinterpret_cast<const char*>(V12_FIXTURE), sizeof(V12_FIXTURE));
        snapshot::Data out;
        check("the v12 fixture decodes under this reader", snapshot::decode(v12, out));
        check("with its denylist and learned device", out.has_deny && same(v12_sample(), out));
        // Written now as v13: its version byte and an empty presence section differ.
        std::string as_v13(v12);
        as_v13[4] = 13;
        as_v13.insert(as_v13.size() - 4, std::string(4, '\0'));
        check("and this build writes it byte for byte, as v13", snapshot::encode(v12_sample()) == as_v13);
    }

    // The reserved push-pref entries (push_pref.h) ride the push prefs record as servers
    // whose names no room code takes, so they need no record or VERSION of their own.
    {
        snapshot::Data in;
        snapshot::PushPref p;
        p.peer = "12D3KooWPhone";
        p.servers.push_back({"~default", "mentions", {}});
        p.servers.push_back({"~dm", "all", {{"12D3KooWMutedSender", "nothing"}}});
        p.servers.push_back({"~sib", "nothing", {{"srv:adult", "nothing"}, {"~at", "7"}}});
        p.servers.push_back({"srv:loud", "all", {}});
        in.push_prefs.push_back(p);
        const std::string bytes = snapshot::encode(in);
        snapshot::Data out;
        check("prefs with a default decode", snapshot::decode(bytes, out));
        check("the default, muted DMs and siblings' marks come back as written",
              out.push_prefs.size() == 1 && out.push_prefs[0].servers.size() == 4 &&
                  out.push_prefs[0].servers[0].server == "~default" &&
                  out.push_prefs[0].servers[0].level == "mentions" &&
                  out.push_prefs[0].servers[0].channels.empty() &&
                  out.push_prefs[0].servers[1].channels[0].channel == "12D3KooWMutedSender" &&
                  out.push_prefs[0].servers[2].channels[1].level == "7");
        check("and re-encode byte for byte", snapshot::encode(out) == bytes);
    }

    if (failures) {
        printf("%d FAILURE(S)\n", failures);
        return 1;
    }
    printf("all ok\n");
    return 0;
}
