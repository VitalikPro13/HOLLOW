// The darwin plugin's native log sink honours the severity Dart asks for
// (review F1, a17): RTCCallbackLogger takes its severity at start:, so the
// stock order (start, then severity) forwarded every INFO line, ICE passwords
// and SFrame key derivations included. Compiles the REAL initLoggerCallback
// body, extracted from FlutterWebRTCPlugin.m by run_native_tests.sh
// (log-sink-severity-darwin), into a stub with the plugin's field and
// postEvent. Links the WebRTC-SDK pod's macOS slice; iOS runs the same body.
// Also the initialize handler's severity step (initializeLogSeverity: and
// str2LogSeverity:): Dart's WebRTC.invokeMethod sends initialize with the
// listener's severity, "none" unless someone set a logger, ahead of the first
// call, and it must not silence the sink setLogSeverity started (a17-share2:
// no native line reached an iPhone's log since the F1 fix).
#import <Foundation/Foundation.h>
#import <WebRTC/RTCCallbackLogger.h>
#import <WebRTC/RTCLogging.h>
#import <WebRTC/RTCMacros.h>

static int infoSeen = 0;
static int warningSeen = 0;

static void postEvent(id sink, NSDictionary* event) {
  (void)sink;
  NSString* line = event[@"data"];
  if ([line containsString:@"probe-info"]) infoSeen++;
  if ([line containsString:@"probe-warning"]) warningSeen++;
}

@interface LogSinkStub : NSObject
@property(nonatomic, strong) id eventSink;
- (void)initLoggerCallback:(RTCLoggingSeverity)severity;
- (void)initializeLogSeverity:(NSString*)severityStr;
- (RTCLoggingSeverity)str2LogSeverity:(NSString*)str;
@end

@implementation LogSinkStub {
  RTC_OBJC_TYPE(RTCCallbackLogger) * loggerCallback;
}
#include "init_logger_callback.inc"
#include "initialize_log_severity.inc"
#include "str2_log_severity.inc"
@end

static int failures = 0;
static void check(BOOL ok, NSString* what) {
  printf("%s %s\n", ok ? "ok  " : "FAIL", what.UTF8String);
  if (!ok) failures++;
}

static void probe(void) {
  infoSeen = 0;
  warningSeen = 0;
  RTCLogInfo(@"probe-info Set ICE ufrag: u pwd: p");
  RTCLogWarning(@"probe-warning");
}

int main(void) {
  @autoreleasepool {
    LogSinkStub* plugin = [LogSinkStub new];

    [plugin initLoggerCallback:RTCLoggingSeverityWarning];
    probe();
    check(infoSeen == 0, @"warning: an INFO line never reaches the sink");
    check(warningSeen == 1, @"warning: a warning line reaches it once");

    [plugin initLoggerCallback:RTCLoggingSeverityWarning];
    probe();
    check(infoSeen == 0 && warningSeen == 1, @"the same severity again changes nothing");

    [plugin initLoggerCallback:RTCLoggingSeverityInfo];
    probe();
    check(infoSeen == 1 && warningSeen == 1, @"info (a diagnosis run) widens it");

    [plugin initLoggerCallback:RTCLoggingSeverityWarning];
    probe();
    check(infoSeen == 0 && warningSeen == 1, @"back to warning narrows it again");

    [plugin initLoggerCallback:RTCLoggingSeverityNone];
    probe();
    check(infoSeen == 0 && warningSeen == 0, @"none forwards nothing");

    LogSinkStub* app = [LogSinkStub new];
    [app initLoggerCallback:RTCLoggingSeverityWarning];
    [app initializeLogSeverity:@"none"];
    probe();
    check(warningSeen == 1, @"initialize with none keeps the warning sink");
    [app initializeLogSeverity:nil];
    probe();
    check(warningSeen == 1, @"initialize without a severity keeps it");
    [app initializeLogSeverity:@"info"];
    probe();
    check(infoSeen == 1 && warningSeen == 1, @"initialize with a real severity applies it");
  }
  printf(failures ? "%d FAILED\n" : "ALL PASS\n", failures);
  return failures ? 1 : 0;
}
