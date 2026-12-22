# HOL-SEC-292: the macOS native log sink forwarded libwebrtc INFO lines, ICE passwords among them, into the debug log

```
ID:          HOL-SEC-292                 Status: Fixed in 0.15.1
Severity:    Low                         (Impact L: the ICE password of each call leg
                                          reached the local debug log, which a person may
                                          send to support; it is useless once the call
                                          ends; Exploitability L: needs the log file, by
                                          holding the device or being sent the log)
Category:    Secrets in logs
Component:   packages/flutter_webrtc/common/darwin/Classes/FlutterWebRTCPlugin.m
             (initLoggerCallback, initializeLogSeverity:),
             lib/src/core/services/webrtc_native_log.dart (WebRtcNativeLog.carriesKey)
Boundary:    TB-4 (Hollow and the device's storage)
Traces to:   R-ME-16, C-37
Attacker:    P-09 a holder of the device or of a debug log the person sent to support
Found:       2026-12-11 (session A, while reading the iPhone screen-share logs)
Affected:    macOS, 0.11.1 to 0.15.0
Fix commit:  8e5dcdf7, 85b32394 (0.15.1)
Disclosure:  published with 0.15.1
```

## Description

Since 0.11.1 Hollow forwards libwebrtc's own log lines into `hollow_debug.log` at warning
level, so that a failing audio device shows up in the log. On Windows and Linux the
sink honours that severity. The darwin plugin, which macOS uses, kept the stock order: it
started its `RTCCallbackLogger` first and set the severity after. The engine fixes a
sink's severity when it starts, so the macOS sink forwarded every INFO line whatever the
app asked for.

INFO lines include the ICE username fragment and password of each call leg, which then
sat in the debug log. libwebrtc's frame cryptor also logs every SFrame key it derives at
INFO. Since 0.12.0 a substring filter (`carriesKey`, HOL-SEC-142) dropped those lines,
and it was the only guard between them and the disk. In 0.11.1, before that filter, the
SFrame key lines reached the log on macOS too. HOL-SEC-142 fixed them, but assumed only a
widened log level wrote them.

iPhone did not forward native lines before 0.15.1.

## Fix

The darwin sink takes its severity before it starts, and a change of severity stops and
restarts it. The plugin's initialize call, which runs before every Dart call with a
default of "none", no longer replaces the severity the app asked for (85b32394; the
first fix had silenced the sink after the first call). The filter also covers the ICE
password and libsrtp's key and salt dumps, so a run widened with `HOLLOW_WEBRTC_LOG=info`
or `verbose` keeps them off the disk too.

## Residual

On a run widened by hand, the substring filter is still what keeps key lines off the
disk.

## Test

`packages/flutter_webrtc/linux/test/run_native_tests.sh log-sink-severity-darwin` (the
real method bodies against the WebRTC pod: an INFO line never reaches a warning sink, a
change restarts it, and initialize with "none" or no severity keeps it) and
`test/webrtc_native_log_test.dart` ("ICE passwords and libsrtp key dumps never reach the
log either").
