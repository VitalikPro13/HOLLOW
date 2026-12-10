// HOL-SEC-273: the ICE server list Dart hands the desktop fork never runs past
// libwebrtc's fixed `RTCConfiguration::ice_servers` array. The relay supplies
// the TURN URIs, so their count is not ours to trust.
//
// Built by run_native_tests.sh with AddressSanitizer around the REAL
// `FlutterWebRTCBase::CreateIceServers` body, cut from
// common/cpp/src/flutter_webrtc_base.cc (ice_servers_body.inc), and the real
// TypeIs/GetValue from flutter_common.h (value_helpers.inc), whose other
// includes need GTK.
#include <flutter/encodable_value.h>

#include <cstdio>
#include <cstdlib>
#include <string>

#include "rtc_types.h"

using flutter::EncodableList;
using flutter::EncodableMap;
using flutter::EncodableValue;
using namespace libwebrtc;

#include "value_helpers.inc"
#include "ice_servers_body.inc"

static int failures = 0;

static void Check(bool ok, const char* what) {
  if (!ok) {
    std::fprintf(stderr, "FAIL: %s\n", what);
    failures++;
  }
}

static std::string TurnUri(int i) {
  return "turn:relay.example:" + std::to_string(3000 + i) + "?transport=udp";
}

// What IceConfigNotifier._compose sends on a trusted leg: the relay's STUN
// entry, then one entry per relay-supplied TURN URI.
static EncodableList TrustedLeg(int servers) {
  EncodableList list;
  list.push_back(EncodableValue(EncodableMap{
      {EncodableValue("urls"), EncodableValue("stun:relay.example:3478")}}));
  for (int i = 1; i < servers; i++) {
    list.push_back(EncodableValue(EncodableMap{
        {EncodableValue("urls"), EncodableValue(TurnUri(i))},
        {EncodableValue("username"), EncodableValue(std::string(80, 'u'))},
        {EncodableValue("credential"), EncodableValue(std::string(80, 'p'))}}));
  }
  return list;
}

static void ParsesAtMostTheArray(int servers) {
  // On the heap so AddressSanitizer sees a write past the object.
  auto* conf = new RTCConfiguration();
  const bool any = CreateIceServers(TrustedLeg(servers), conf->ice_servers);
  Check(any, "a non-empty list reports servers");
  Check(conf->ice_servers[0].uri.std_string() == "stun:relay.example:3478",
        "the STUN entry comes first");
  const int kept = servers < kMaxIceServerSize ? servers : kMaxIceServerSize;
  for (int i = 1; i < kept; i++) {
    Check(conf->ice_servers[i].uri.std_string() == TurnUri(i),
          "each TURN URI keeps its own entry, in order");
    Check(conf->ice_servers[i].password.std_string() == std::string(80, 'p'),
          "each TURN entry keeps its credential");
  }
  Check(conf->type == IceTransportsType::kAll,
        "the fields after the array are untouched");
  delete conf;
}

int main() {
  Check(kMaxIceServerSize == 8, "libwebrtc's ICE server array holds 8");
#ifdef RUST_MAX_TURN_URIS
  // ws_client.rs caps the relay's TURN URIs so the STUN entry and every TURN
  // URI fit; a different array size must move that cap with it.
  Check(RUST_MAX_TURN_URIS + 1 == kMaxIceServerSize,
        "the Rust TURN URI cap plus the STUN entry fills the native array");
#else
  Check(false, "built without the Rust cap (run_native_tests.sh passes it)");
#endif
  for (int servers : {1, 7, 8, 9, 12, 64}) {
    ParsesAtMostTheArray(servers);
  }
  auto* empty = new RTCConfiguration();
  Check(!CreateIceServers(EncodableList(), empty->ice_servers),
        "an empty list reports none");
  delete empty;
  if (failures != 0) return 1;
  std::printf("ice_servers_test: ok\n");
  return 0;
}
