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
      700, {{700, L"explorer.exe"}, {100, L"hollow.exe"}, {200, L"notepad.exe"}},
      t, kSelf, {});
  Check(s.picks.empty(), "a window above Hollow captures nothing");
}

void ExplorerWindowWithItsLauncherGone() {
  std::puts("an Explorer window when Hollow's launcher has exited");
  ProcTable t = Desktop();
  t[100].parent = 9999;  // started by a launcher that exited (relaunch, .cmd)
  t[300] = {700, L"spotify.exe", 20};  // an app started from the taskbar
  t[710] = {700, L"explorer.exe", 21};  // a folder window in its own process
  Selection s = PickShareSources(
      700, {{700, L"explorer.exe"}, {300, L"spotify.exe"}, {710, L"explorer.exe"}},
      t, kSelf, {});
  Check(s.picks.empty(), "explorer.exe (the desktop's tree) is never captured");
  Check(Has(s.refused, 700), "the shell host is refused as a candidate");
  Check(!Has(s.refused, 710),
        "a shell host's image names no app: other explorer.exe never match");
  Selection folder = PickShareSources(710, {{710, L"explorer.exe"}}, t, kSelf, {});
  Check(folder.picks.empty(), "a folder window's own explorer.exe neither");
}

void SystemHostsAreNeverCaptured() {
  std::puts("a shell or system host that renders is never an INCLUDE root");
  ProcTable t = Desktop();
  t[100].parent = 9999;
  const wchar_t* hosts[] = {L"sihost.exe", L"applicationframehost.exe",
                            L"svchost.exe", L"dllhost.exe", L"taskhostw.exe",
                            L"runtimebroker.exe", L"dwm.exe", L"audiodg.exe"};
  uint32_t pid = 1200;
  for (const wchar_t* h : hosts) {
    t[pid] = {4, h, 2};
    t[pid + 1] = {pid, L"app.exe", 30};  // an app it hosts
    Selection s = PickShareSources(pid, {{pid, h}, {pid + 1, L"app.exe"}}, t,
                                   kSelf, {});
    std::string what = "nothing from ";
    for (const wchar_t* c = h; *c; ++c) what += static_cast<char>(*c);
    Check(s.picks.empty(), what.c_str());
    pid += 2;
  }
}

void HollowsOwnWindowIsRefused() {
  std::puts("a share naming Hollow's own process captures nothing");
  ProcTable t = Desktop();
  Selection s = PickShareSources(100, {{100, L"hollow.exe"}}, t, kSelf, {});
  Check(s.picks.empty(), "Hollow is not captured");
}

void HollowsOwnWindowNeverTakesItsChildren() {
  std::puts("sharing Hollow's own window never captures what Hollow started");
  ProcTable t = Desktop();
  t[103] = {100, L"screen_audio_capturer.exe", 45};  // plays a watched share
  t[800] = {100, L"chrome.exe", 60};                 // a browser Hollow opened
  t[801] = {800, L"chrome.exe", 61};
  Selection s = PickShareSources(
      100,
      {{100, L"hollow.exe"}, {102, L"screen_audio_capturer.exe"},
       {103, L"screen_audio_capturer.exe"}, {801, L"chrome.exe"}},
      t, kSelf, {});
  Check(!Has(Pids(s), 103), "the share-audio renderer is not captured");
  Check(!Has(Pids(s), 102), "the voice render child is not captured");
  Check(s.picks.empty(), "nothing at all");
}

void HollowsOwnImagesAreNeverCaptured() {
  std::puts("a process with Hollow's or the capturer's image is never captured");
  ProcTable t = Desktop();
  t[200] = {700, L"app.exe", 20};                     // the shared window
  t[201] = {200, L"screen_audio_capturer.exe", 21};   // same image as ours
  t[202] = {200, L"hollow.exe", 22};                  // a second Hollow
  Selection s = PickShareSources(
      200,
      {{201, L"screen_audio_capturer.exe"}, {202, L"hollow.exe"}}, t, kSelf, {});
  Check(s.picks.empty(), "neither is picked");
  Check(Has(s.refused, 201) && Has(s.refused, 202), "both are refused");

  std::puts("a renamed Hollow: its own image, and any hollow.exe, are refused");
  t[100].image = L"hollow-portable.exe";
  t[203] = {200, L"hollow-portable.exe", 23};
  Selection r = PickShareSources(
      200, {{202, L"hollow.exe"}, {203, L"hollow-portable.exe"}}, t, kSelf, {});
  Check(r.picks.empty() && Has(r.refused, 202) && Has(r.refused, 203),
        "both are refused");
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
  Check(!Has(Pids(s), 100) && !Has(s.refused, 100),
        "the browser's family stops below Hollow: Hollow is not even matched");
  Check(!Has(Pids(s), 102), "the voice render child is not captured");
}

void EditorThatStartedHollow() {
  std::puts("an editor Hollow runs under: nothing, even its helpers");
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
  Check(s.picks.empty(), "a window above Hollow captures nothing");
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

void SystemHostBoundary() {
  std::puts("a window under a system host never climbs past it");
  ProcTable t = Desktop();
  t[640] = {0, L"launcher.exe", 2};
  t[650] = {640, L"dllhost.exe", 3};
  t[660] = {650, L"app.exe", 20};    // the shared window
  t[641] = {640, L"other.exe", 4};   // the launcher's other child, playing
  Selection s = PickShareSources(660, {{641, L"other.exe"}}, t, kSelf, {});
  Check(s.picks.empty(), "the launcher's other child is not picked");
}

void ReusedParentPid() {
  std::puts("a parent pid reused by a younger process is not a parent");
  ProcTable t = Desktop();
  t[200] = {700, L"app.exe", 90};        // the shared window, started late
  t[201] = {200, L"other.exe", 30};      // its "parent" 200 is younger
  Selection s = PickShareSources(200, {{201, L"other.exe"}}, t, kSelf, {});
  Check(s.picks.empty(), "an older process is not under a younger one");
  t[100].parent = 200;  // Hollow's dead launcher's pid, reused by the app
  Selection h = PickShareSources(200, {{200, L"app.exe"}}, t, kSelf, {});
  Check(h.picks.empty(), "the process holding that pid is never captured");
  t[250] = {700, L"app.exe", 95};  // a sibling the image rule would match
  Selection i = PickShareSources(250, {{200, L"app.exe"}, {250, L"app.exe"}}, t,
                                 kSelf, {});
  Check(Pids(i) == std::vector<uint32_t>{250} && Has(i.refused, 200),
        "nor reached as a match of another window");
  t[260] = {700, L"shell.exe", 5};     // a window's app, older than all
  t[200].parent = 260;                 // that pid's holder runs under it
  t[201] = {200, L"other.exe", 96};    // and has a child that renders
  Selection j = PickShareSources(260, {{201, L"other.exe"}}, t, kSelf, {});
  Check(j.picks.empty(), "nothing is reached through that process");
}

void KeptPidsAreJudgedAgain() {
  std::puts("a captured pid stays only while it still matches the window");
  ProcTable t = Desktop();
  t[200] = {700, L"app.exe", 20};
  Selection gone = PickShareSources(200, {{200, L"app.exe"}}, t, kSelf, {555});
  Check(!Has(Pids(gone), 555), "a kept pid absent from the snapshot is dropped");
  t[556] = {700, L"unrelated.exe", 99};
  Selection other = PickShareSources(200, {{200, L"app.exe"}}, t, kSelf, {556});
  Check(!Has(Pids(other), 556),
        "a kept pid that no longer matches the window is dropped");
  t[557] = {200, L"helper.exe", 30};
  t[558] = {700, L"app.exe", 31};
  Selection still = PickShareSources(200, {}, t, kSelf, {557, 558});
  Check(Pids(still) == std::vector<uint32_t>{557, 558},
        "a kept pid that still matches stays without a session");
}

void LauncherThatRenders() {
  std::puts("(documented) a launcher that renders itself is captured with its tree");
  ProcTable t = Desktop();
  t[400] = {700, L"steam.exe", 15};
  t[401] = {400, L"game.exe", 30};
  t[402] = {400, L"othergame.exe", 31};
  Selection s = PickShareSources(
      401, {{400, L"steam.exe"}, {401, L"game.exe"}, {402, L"othergame.exe"}}, t,
      kSelf, {});
  Check(Pids(s) == std::vector<uint32_t>{400},
        "the launcher root, as rules_media_calls says");
}

void ExitedSessionsAndMissingSelf() {
  std::puts("a session of an exited process, and an unknown capturer");
  ProcTable t = Desktop();
  t[200] = {700, L"app.exe", 20};
  Selection gone = PickShareSources(200, {{250, L"app.exe"}}, t, kSelf, {});
  Check(gone.picks.empty() && !Has(gone.refused, 250),
        "an exited process is never matched");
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
  ExplorerWindowWithItsLauncherGone();
  SystemHostsAreNeverCaptured();
  HollowsOwnWindowIsRefused();
  HollowsOwnWindowNeverTakesItsChildren();
  HollowsOwnImagesAreNeverCaptured();
  BrowserStartedByHollow();
  EditorThatStartedHollow();
  ShellBoundary();
  ShellRootNeverPicked();
  SystemHostBoundary();
  ReusedParentPid();
  KeptPidsAreJudgedAgain();
  LauncherThatRenders();
  ExitedSessionsAndMissingSelf();
  Cap();
  if (failures) {
    std::printf("%d check(s) failed\n", failures);
    return 1;
  }
  std::puts("all share-pick checks passed");
  return 0;
}
