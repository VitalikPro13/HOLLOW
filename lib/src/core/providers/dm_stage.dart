import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/call_provider.dart';

/// Something in the call needs the stage (D2): a camera on either side, or a
/// share being watched or sent. An unwatched offer does not.
bool dmStageForced(CallState call) =>
    call.isVideoEnabled ||
    call.remoteVideoEnabled ||
    call.isScreenSharing ||
    call.watchingRemoteShare;

/// The call id whose stage the user opened with "Open the call".
final dmStageOpenedProvider = StateProvider<String?>((_) => null);

/// Whether the DM call shows its stage: a call recording started from it
/// lasts as long as this holds (#171).
bool dmStageUp(CallState call, String? openedCallId) =>
    (call.status == CallStatus.active ||
        call.status == CallStatus.connecting) &&
    (dmStageForced(call) || (call.callId != null && openedCallId == call.callId));
