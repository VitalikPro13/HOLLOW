// #185: which processes a Windows WINDOW share captures (share_audio_pick.cc,
// the shipped decision of screen_audio_capturer.exe), over hand-built process
// trees. Built by run_native_tests.sh share-pick on any host.

#include "share_audio_pick.h"

#include <algorithm>
#include <cstdio>
#include <string>
#include <vector>

using share_audio::kMaxShareSources;
using share_audio::PickShareSources;
using share_audio::ProcTable;
using share_audio::Selection;
using share_audio::Session;

namespace {

int failures = 0;

void Check(bool ok, const char* what) {
  std::printf("  %s %s\n", ok ? "ok  " : "FAIL", what);
  if (!ok) ++failures;
}

std::vector<uint32_t> Pids(const Selection& s) {
  std::vector<uint32_t> out;
  for (const auto& p : s.picks) out.push_back(p.pid);
  std::sort(out.begin(), out.end());
  return out;
}

bool Has(const std::vector<uint32_t>& v, uint32_t pid) {
  return std::find(v.begin(), v.end(), pid) != v.end();
}

// A desktop: winlogon -> userinit-less explorer -> apps, and Hollow (100)
// started from the shell with its capturer (101) and voice render child (102).
ProcTable Desktop() {
  ProcTable t;
  t[4] = {0, L"system", 1};
  t[600] = {4, L"winlogon.exe", 2};
  t[700] = {600, L"explorer.exe", 3};
  t[100] = {700, L"hollow.exe", 10};
  t[101] = {100, L"screen_audio_capturer.exe", 50};
  t[102] = {100, L"screen_audio_capturer.exe", 40};
  return t;
}

constexpr uint32_t kSelf = 101;

void SilentAppGetsPickedOnceItPlays() {
  std::puts("a window whose app has not played yet is picked once it plays");
  ProcTable t = Desktop();
  t[200] = {700, L"toneapp.exe", 20};
  Selection before = PickShareSources(200, {}, t, kSelf, {});
  Check(before.picks.empty(), "no session at share start: nothing to capture");
  Selection after = PickShareSources(200, {{200, L"toneapp.exe"}}, t, kSelf, {});
  Check(Pids(after) == std::vector<uint32_t>{200},
        "the session it opens later is picked on the next look");
}

void BrowserAudioServiceByImage() {
  std::puts("a browser tab window captures the browser's audio service");
  ProcTable t = Desktop();
  t[300] = {700, L"brave.exe", 20};   // browser root, no session
  t[301] = {300, L"brave.exe", 21};   // renderer owning the window
  t[302] = {300, L"brave.exe", 22};   // audio service
  t[400] = {700, L"spotify.exe", 23}; // another app playing
  Selection s = PickShareSources(
      301, {{302, L"brave.exe"}, {400, L"spotify.exe"}}, t, kSelf, {});
  Check(Pids(s) == std::vector<uint32_t>{302}, "only the audio service");
}

void AudioServiceRestartsUnderNewPid() {
  std::puts("an audio service that restarts under a new pid is picked again");
  ProcTable t = Desktop();
  t[300] = {700, L"brave.exe", 20};
  t[301] = {300, L"brave.exe", 21};
  t[303] = {300, L"brave.exe", 30};  // the new audio service; 302 exited
  Selection s = PickShareSources(301, {{303, L"brave.exe"}}, t, kSelf, {});
  Check(Pids(s) == std::vector<uint32_t>{303}, "the new pid is picked");
}

void OnlyTheTopOfAFamily() {
  std::puts("a parent and its child both rendering: only the parent");
  ProcTable t = Desktop();
  t[500] = {700, L"app.exe", 20};
  t[501] = {500, L"app.exe", 21};
  t[502] = {501, L"helper.exe", 22};
  Selection s = PickShareSources(
      500, {{501, L"app.exe"}, {500, L"app.exe"}, {502, L"helper.exe"}}, t,
      kSelf, {});
  Check(Pids(s) == std::vector<uint32_t>{500}, "the parent alone");
  Check(Has(s.covered, 501) && Has(s.covered, 502),
        "child and grandchild are covered by it");

  std::puts("a parent that opens audio later replaces its child's capture");
  Selection later = PickShareSources(
      500, {{501, L"app.exe"}, {500, L"app.exe"}}, t, kSelf, {501});
  Check(Pids(later) == std::vector<uint32_t>{500}, "the parent is picked");
  Check(Has(later.covered, 501), "the kept child is covered, to be removed");
}

void ExplorerWindowNeverTakesHollow() {
  std::puts("sharing an Explorer window never captures explorer.exe's tree");
  ProcTable t = Desktop();
  t[200] = {700, L"notepad.exe", 20};
  Selection s = PickShareSources(
      700, {{700, L"explorer.exe"}, {100, L"hollow.exe"}}, t, kSelf, {});
  Check(s.picks.empty(), "nothing is captured");
  Check(Has(s.refused, 700), "explorer.exe, above Hollow, is refused");
}

void HollowsOwnWindowIsRefused() {
  std::puts("a share naming Hollow's own process captures nothing");
  ProcTable t = Desktop();
  Selection s = PickShareSources(100, {{100, L"hollow.exe"}}, t, kSelf, {});
  Check(s.picks.empty() && Has(s.refused, 100), "Hollow refused");
}

void BrowserStartedByHollow() {
  std::puts("a browser Hollow started never climbs into Hollow's tree");
  ProcTable t = Desktop();
  t[800] = {100, L"chrome.exe", 60};  // window, child of Hollow
  t[801] = {800, L"chrome.exe", 61};  // its audio service
  Selection s = PickShareSources(
      800, {{100, L"hollow.exe"}, {801, L"chrome.exe"}, {102, L"screen_audio_capturer.exe"}},
      t, kSelf, {});
  Check(Pids(s) == std::vector<uint32_t>{801}, "only the browser's audio");
  Check(Has(s.refused, 100) || !Has(Pids(s), 100), "Hollow is not captured");
  Check(!Has(Pids(s), 102), "the voice render child is not captured");
}

void EditorThatStartedHollow() {
  std::puts("an editor Hollow runs under: its own helpers only");
  ProcTable t;
  t[4] = {0, L"system", 1};
  t[700] = {4, L"explorer.exe", 2};
  t[900] = {700, L"code.exe", 5};    // editor main, owns the window
  t[901] = {900, L"code.exe", 6};    // editor audio helper
  t[910] = {900, L"pwsh.exe", 7};    // terminal
  t[100] = {910, L"hollow.exe", 10};
  t[101] = {100, L"screen_audio_capturer.exe", 50};
  t[102] = {100, L"screen_audio_capturer.exe", 40};
  Selection s = PickShareSources(
      900,
      {{900, L"code.exe"}, {901, L"code.exe"}, {100, L"hollow.exe"},
       {102, L"screen_audio_capturer.exe"}},
      t, kSelf, {});
  Check(Pids(s) == std::vector<uint32_t>{901}, "the helper, not the main");
  Check(Has(s.refused, 900), "the editor main, above Hollow, is refused");
  Check(!Has(Pids(s), 100), "Hollow is not captured");
  Check(!Has(Pids(s), 102), "nothing under Hollow comes in");
}

void ShellBoundary() {
  std::puts("an app started from the shell never claims a sibling app");
  ProcTable t = Desktop();
  t[200] = {700, L"app.exe", 20};
  t[201] = {700, L"music.exe", 21};
  Selection s = PickShareSources(200, {{201, L"music.exe"}}, t, kSelf, {});
  Check(s.picks.empty(), "the sibling is not picked");
}

void ShellRootNeverPicked() {
  std::puts("a window started from the shell never climbs into the shell");
  ProcTable t;
  t[4] = {0, L"system", 1};
  t[650] = {4, L"svchost.exe", 2};
  t[700] = {4, L"explorer.exe", 3};  // not above Hollow here
  t[100] = {650, L"hollow.exe", 10};
  t[101] = {100, L"screen_audio_capturer.exe", 50};
  t[200] = {700, L"app.exe", 20};
  Selection s = PickShareSources(
      200, {{700, L"explorer.exe"}, {200, L"app.exe"}}, t, kSelf, {});
  Check(Pids(s) == std::vector<uint32_t>{200},
        "the app alone, never explorer.exe's whole tree");
}

void ReusedParentPid() {
  std::puts("a parent pid reused by a younger process is not a parent");
  ProcTable t = Desktop();
  t[200] = {700, L"app.exe", 90};        // the shared window, started late
  t[201] = {200, L"other.exe", 30};      // its "parent" 200 is younger
  Selection s = PickShareSources(200, {{201, L"other.exe"}}, t, kSelf, {});
  Check(s.picks.empty(), "an older process is not under a younger one");
  t[100].parent = 200;  // Hollow's parent pid reused by the shared app
  Selection h = PickShareSources(200, {{200, L"app.exe"}}, t, kSelf, {});
  Check(Pids(h) == std::vector<uint32_t>{200},
        "a younger app is not above Hollow");
}

void ExitedSessionsAndMissingSelf() {
  std::puts("a session of an exited process, and an unknown capturer");
  ProcTable t = Desktop();
  t[200] = {700, L"app.exe", 20};
  Selection gone = PickShareSources(200, {{250, L"app.exe"}}, t, kSelf, {});
  Check(gone.picks.empty(), "an exited process is never picked");
  Selection blind = PickShareSources(200, {{200, L"app.exe"}}, t, 9999, {});
  Check(blind.picks.empty(), "no place for the capturer: nothing picked");
}

void Cap() {
  std::puts("never more than kMaxShareSources captures");
  ProcTable t = Desktop();
  t[300] = {700, L"brave.exe", 20};
  std::vector<Session> sessions;
  for (uint32_t pid = 1000; pid < 1030; ++pid) {
    t[pid] = {700, L"brave.exe", 30};
    sessions.push_back({pid, L"brave.exe"});
  }
  Selection s = PickShareSources(300, sessions, t, kSelf, {1029});
  Check(s.picks.size() == kMaxShareSources, "capped");
  Check(Has(Pids(s), 1029), "a live capture keeps its place");
}

}  // namespace

int main() {
  SilentAppGetsPickedOnceItPlays();
  BrowserAudioServiceByImage();
  AudioServiceRestartsUnderNewPid();
  OnlyTheTopOfAFamily();
  ExplorerWindowNeverTakesHollow();
  HollowsOwnWindowIsRefused();
  BrowserStartedByHollow();
  EditorThatStartedHollow();
  ShellBoundary();
  ShellRootNeverPicked();
  ReusedParentPid();
  ExitedSessionsAndMissingSelf();
  Cap();
  if (failures) {
    std::printf("%d check(s) failed\n", failures);
    return 1;
  }
  std::puts("all share-pick checks passed");
  return 0;
}
