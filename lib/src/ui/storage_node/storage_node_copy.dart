import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';

/// Every word the storage node screens say, in one place so the surfaces never
/// drift apart (and the copy test reads them all).

// -- Settings > Storage node --

const kNodePageTitle = 'Storage node';
const kNodeIntro =
    'A storage node is a computer you run that keeps copies of your files. '
    'Your other devices and the friends you choose can get them from it while '
    'this device is off.';
const kNodeNotConnected = 'No node connected';
const kNodeReadFailedTitle = "Couldn't read your node setting";
const kNodeReadFailedNote =
    'Hollow may still be starting. Try again in a moment.';
const kNodeAddressLabel = 'Node address';
const kNodeAddressHint = 'https://node.example.org';
const kNodeTokenLabel = 'Setup token';
const kNodeTokenHint = 'Printed by hollow-blobd setup-token';
const kNodeSetupNote =
    'Run hollow-blobd setup-token on the node. It prints the token and the '
    "node's fingerprint, which Hollow asks you to compare next. If you set "
    'this node up before, run hollow-blobd node-key instead. It prints the '
    'fingerprint, and you need no token.';
const kNodeSetupLine =
    "Set up hollow-blobd on the node's computer first, then connect to it here.";
const kNodeSetupInfo =
    'Run hollow-blobd setup-token on the node. It prints a setup token and the '
    "node's fingerprint. You type the token here and compare the fingerprint "
    'before Hollow trusts the node. A node you set up before needs no token. '
    'Run hollow-blobd node-key there to see its fingerprint.';
const kNodeConnect = 'Connect';
const kNodeConnectTitle = 'Connect a storage node';
const kNodeChangeTitle = 'Change the node address';
const kNodeNext = 'Next';
const kNodeTryAgain = 'Try again';
const kNodeAddressNote =
    'Enter the address your node answers at. Hollow reads its fingerprint '
    'next, before anything is trusted.';
const kNodePhoneNone = 'No storage node yet. Set one up in Hollow on a computer.';
const kNodePhoneManage = 'Change or remove your node in Hollow on a computer.';

const kNodeYourNode = 'Your node';
const kNodeStatus = 'Status';
const kNodeAddress = 'Address';
const kNodeFingerprint = 'Fingerprint';
const kNodeSpace = 'Space';
const kNodeFriendsUsing = 'Friends using it';
const kNodeTest = 'Test connection';
const kNodeChange = 'Change';
const kNodeRemoveTitle = 'Remove this node';
const kNodeRemoveSubtitle =
    'Your devices stop using it, and friends who use it are told.';
const kNodeRemove = 'Remove';
const kNodeCheckKey = 'Check fingerprint';
const kNodeLimitsNote = 'The node computer sets these limits.';
const kNodeHomeWarning = "Friends can't reach a home network address.";
const kNodeHomeInfo =
    'This address leads to your home network, so only devices there can reach '
    'it. Change it to one that works from outside your home. If yours already '
    'does, ignore the warning.';

String nodeStatusText(OwnNodeView n, DateTime now) => switch (n.health) {
      OwnNodeHealth.checking => 'Checking...',
      OwnNodeHealth.ok => 'Working. ${_checked(n.checkedAt, now)}',
      OwnNodeHealth.notAnswering =>
        'Not answering. ${_checked(n.checkedAt, now)}',
      OwnNodeHealth.full => "Full, so new files aren't stored on it.",
      OwnNodeHealth.missing =>
        'It answers, but some files Hollow put on it are gone. '
            '${_checked(n.checkedAt, now)}',
      OwnNodeHealth.keyChanged =>
        'This address now answers with a different key, so Hollow stopped '
            'using it. Check the fingerprint on the node computer.',
    };

String _checked(DateTime? at, DateTime now) {
  if (at == null) return 'Not checked yet.';
  final mins = now.difference(at).inMinutes;
  if (mins < 1) return 'Checked just now.';
  if (mins == 1) return 'Checked a minute ago.';
  if (mins < 60) return 'Checked $mins minutes ago.';
  final hours = mins ~/ 60;
  return hours == 1 ? 'Checked an hour ago.' : 'Checked $hours hours ago.';
}

String nodeSpaceText(OwnNodeView n) {
  final used = n.usedBytes, quota = n.quotaBytes;
  if (used == null || quota == null) return 'Not known yet';
  return '${nodeBytes(used)} of ${nodeBytes(quota)} used';
}

String? nodeFileLimitText(OwnNodeView n) => n.maxFileBytes == null
    ? null
    : 'Files up to ${nodeBytes(n.maxFileBytes!)}. $kNodeLimitsNote';

String nodeBytes(int b) {
  const k = 1024;
  if (b < k * k) return '${(b / k).toStringAsFixed(0)} KB';
  if (b < k * k * k) return '${(b / (k * k)).toStringAsFixed(0)} MB';
  final g = b / (k * k * k);
  final shown = g >= 100 ? g.toStringAsFixed(0) : g.toStringAsFixed(1);
  return '${shown.endsWith('.0') ? shown.substring(0, shown.length - 2) : shown} GB';
}

String nodeFriendsUsingText(List<String> names) => switch (names.length) {
      0 => 'No friends use it yet.',
      1 => '${names[0]} uses it.',
      2 => '${names[0]} and ${names[1]} use it.',
      _ => '${names[0]}, ${names[1]} and ${names.length - 2} more use it.',
    };

// -- First trust (TOFU, Q12) --

const kNodeTrustTitle = "Check the node's fingerprint";
const kNodeTrustBody =
    'Compare this with the fingerprint hollow-blobd printed on the node '
    "computer. If they don't match, don't connect.";
const kNodeTrustConfirm = 'They match';
const kNodeTrustTokenNote =
    'This node is new, so it also needs the setup token hollow-blobd printed.';
/// [fp] as two lines of four groups, so a narrow field never wraps inside a
/// group (a split group reads as a mismatch when comparing); other shapes as is.
String nodeFingerprintLines(String fp) {
  final groups = fp.split('-');
  if (groups.length != 8) return fp;
  return '${groups.take(4).join('-')}\n${groups.skip(4).join('-')}';
}

const kNodeFingerprintTrusted = 'Fingerprint you trusted';
const kNodeFingerprintNew = 'New fingerprint';
const kNodeKeyReading = 'Reading the key the node answers with...';
const kNodeKeyReadFailed = "Couldn't read the key the node answers with.";
const kNodeKeyChangedTitle = 'The node has a new key';
const kNodeKeyChangedBody =
    'This address answered with a different key than the one you trusted. '
    'If you reinstalled the node, compare the new fingerprint with what '
    "hollow-blobd prints. If you didn't, someone else may be answering at "
    'this address.';
const kNodeKeyChangedConfirm = 'Trust the new key';

// -- Settings > Security > Privacy --

const kNodeWhoTitle = 'Who may use my storage node';
const kNodeWhoOptions = [
  ('none', 'Nobody'),
  ('all', 'All friends'),
  ('picked', 'Picked friends'),
];
String nodeWhoSubtitle(String mode, {int leftOut = 0}) => switch (mode) {
      'all' when leftOut > 0 =>
        "Friends you didn't leave out get an offer, which shows them your "
            "node's address.",
      'all' =>
        "Every friend gets an offer, which shows them your node's address.",
      'picked' =>
        "Friends you pick get an offer, which shows them your node's address.",
      _ => 'Only your own devices use it.',
    };
const kNodeWhoInfo =
    'Each friend decides whether to use it. One who accepts can download what '
    'you send them from your node while your devices are off, and gets files '
    'too big to send without a node. You can stop offering it to anyone later.';
const kNodeWhoNoNode = 'Connect a storage node first.';
const kNodePickedTitle = 'Picked friends';
const kNodePickedNone = 'No one picked yet.';
const kNodeChoose = 'Choose';
const kNodePickTitle = 'Who may use your storage node';
const kNodePickBody =
    'Each friend you pick gets an offer. Nothing of yours changes until '
    'they accept.';
const kNodePickSave = 'Save';
const kNodePickFilter = 'Find a friend';
const kNodePickNoFriends = 'No friends yet';
const kNodePickNoFriendsHint = 'Friends you add show up here.';
const kNodePickNoMatch = 'No one matches';
const kNodeLeftOutTitle = 'Left out';
const kNodeLeftOutBody =
    'Every friend gets an offer, including friends you add later. Turn '
    'someone off to leave them out.';

String nodeLeftOutText(List<String> names) => switch (names.length) {
      0 => 'No one. Friends you add later get an offer too.',
      1 => names[0],
      2 => '${names[0]} and ${names[1]}',
      _ => '${names[0]}, ${names[1]} and ${names.length - 2} more',
    };

String nodePickedText(List<String> names) => switch (names.length) {
      0 => kNodePickedNone,
      1 => names[0],
      2 => '${names[0]} and ${names[1]}',
      _ => '${names[0]}, ${names[1]} and ${names.length - 2} more',
    };

const kNodeOffersTitle = 'Storage node offers from friends';
const kNodeOffersOptions = [
  ('ask', 'Ask me'),
  ('always', 'Always accept'),
  ('never', 'Never'),
];
String nodeOffersSubtitle(String value) => switch (value) {
      'always' => "You use a friend's node as soon as they offer it, and its "
          'host sees your IP address.',
      'never' => 'Offers are turned down for you, and your friend sees that.',
      _ => 'You choose each time a friend offers their node.',
    };

const kNodeOffersInfo =
    "A friend's storage node keeps the files they send you, so you can download "
    'them while your friend is offline. Its host sees your IP address when you '
    'download from it.';

// -- The incoming offer --

String nodeOfferTitle(String name) => '$name offers you their storage node';
String nodeOfferBody(String name) =>
    "Files $name sends you stay available from it while $name is offline. "
    'Its host sees your IP address when you download.';
const kNodeOfferAccept = 'Accept';
const kNodeOfferAccepted = 'You accepted. Change this in their profile.';
const kNodeOfferDeclined = 'You said not now. Change this in their profile.';
const kNodeOfferNotNow = 'Not now';
const kNodeOfferNotificationBody = 'Offers you their storage node';

String nodeForeignOfferText(String name) =>
    "$name's app reported answering a storage node offer from you. Your "
    'devices have no record of that offer, so nothing changed.';
const kNodeForeignDismiss = 'Dismiss';

// -- The node link in a DM --

const kNodeLinkSection = 'Storage node';
String nodeTheirNode(String name) => "$name's node";
const kNodeStopOffering = 'Stop offering';
const kNodeOffer = kNodeOfferAction;
String nodeNotOfferedLine(String name) => 'Not offered to $name.';
const kNodeStopUsing = 'Stop using';
const kNodeUseIt = 'Use it';

enum NodeTone { good, neutral, problem }

/// One status line: what is true, and how it reads.
class NodeLine {
  final String text;
  final NodeTone tone;
  const NodeLine(this.text, this.tone);
}

/// Our node, as offered to the friend [name].
NodeLine nodeOwnerLine(NodeLinkView v, String name) {
  if (v.theyAccepted == null) {
    return NodeLine('Offered. $name hasn\'t answered yet.', NodeTone.neutral);
  }
  if (v.theyAccepted == false) {
    return NodeLine('$name said not now.', NodeTone.neutral);
  }
  if (v.ourNodeOk == false) {
    return const NodeLine("Your node isn't answering.", NodeTone.problem);
  }
  if (v.theirFriendOk == false) {
    return NodeLine("$name can't reach it.", NodeTone.problem);
  }
  if (v.ourNodeOk == true && v.theirFriendOk == true) {
    return NodeLine('$name uses it. Working for both of you.', NodeTone.good);
  }
  return NodeLine('$name uses it.', NodeTone.neutral);
}

/// The friend [name]'s node, as offered to us.
NodeLine nodeFriendLine(NodeLinkView v, String name) {
  if (v.weAccepted == null) {
    return NodeLine("$name offered it. You haven't answered.",
        NodeTone.neutral);
  }
  if (v.weAccepted == false) {
    return const NodeLine('You said not now.', NodeTone.neutral);
  }
  if (v.theirOwnerOk == false) {
    return NodeLine("$name's node isn't working right now.", NodeTone.problem);
  }
  if (v.weReachTheirs == false) {
    return v.theirNodeHome
        ? NodeLine(nodeFriendHomeLine(name), NodeTone.problem)
        : const NodeLine(
            "You can't reach it from this device.", NodeTone.problem);
  }
  if (v.theirOwnerOk == true && v.weReachTheirs == true) {
    return const NodeLine('You use it. Working for both of you.', NodeTone.good);
  }
  return const NodeLine('You use it.', NodeTone.neutral);
}

String nodeFriendHomeLine(String name) =>
    "It's on $name's home network, so you can't reach it from here.";

/// What a screen reader hears after the profile button's own label while the
/// link has a problem: the warning dot says it to the eye.
const kNodeLinkProblemLabel = 'storage node not working';

/// Whether the profile button carries its warning dot.
bool nodeLinkHasProblem(NodeLinkView v) =>
    (v.weOffer && nodeOwnerLine(v, '').tone == NodeTone.problem) ||
    (v.theyOffer && nodeFriendLine(v, '').tone == NodeTone.problem);
