import 'package:flutter/widgets.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The rail's groups, in order. About and Get help stand apart after them.
enum SettingsGroup { account, app, connection }

extension SettingsGroupMeta on SettingsGroup {
  String get label => switch (this) {
        SettingsGroup.account => 'Account',
        SettingsGroup.app => 'App',
        SettingsGroup.connection => 'Connection and data',
      };
}

extension SettingsCategoryMeta on SettingsCategory {
  String get label => switch (this) {
        SettingsCategory.profile => 'Profile',
        SettingsCategory.security => 'Security',
        SettingsCategory.devices => 'Devices',
        SettingsCategory.appearance => 'Appearance',
        SettingsCategory.expressions => 'Stickers, GIFs & emotes',
        SettingsCategory.accessibility => 'Accessibility',
        SettingsCategory.notifications => 'Notifications',
        SettingsCategory.audio => 'Audio & video',
        SettingsCategory.streamOverlay => 'Stream overlay',
        SettingsCategory.shortcuts => 'Shortcuts',
        SettingsCategory.network => 'Network',
        SettingsCategory.storage => 'Files & storage',
        SettingsCategory.storageNode => 'Storage box',
        SettingsCategory.about => 'About',
        SettingsCategory.help => 'Get help',
      };

  IconData get icon => switch (this) {
        SettingsCategory.profile => LucideIcons.user,
        SettingsCategory.security => LucideIcons.shield,
        SettingsCategory.devices => LucideIcons.smartphone,
        SettingsCategory.appearance => LucideIcons.palette,
        SettingsCategory.expressions => LucideIcons.sticker,
        SettingsCategory.accessibility => LucideIcons.accessibility,
        SettingsCategory.notifications => LucideIcons.bell,
        SettingsCategory.audio => LucideIcons.mic,
        SettingsCategory.streamOverlay => LucideIcons.cast,
        SettingsCategory.shortcuts => LucideIcons.keyboard,
        SettingsCategory.network => LucideIcons.globe,
        SettingsCategory.storage => LucideIcons.hardDrive,
        SettingsCategory.storageNode => LucideIcons.server,
        SettingsCategory.about => LucideIcons.info,
        SettingsCategory.help => LucideIcons.lifeBuoy,
      };

  /// Null for About and Get help, which sit apart at the end of the rail.
  SettingsGroup? get group => switch (this) {
        SettingsCategory.profile ||
        SettingsCategory.security ||
        SettingsCategory.devices =>
          SettingsGroup.account,
        SettingsCategory.appearance ||
        SettingsCategory.expressions ||
        SettingsCategory.accessibility ||
        SettingsCategory.notifications ||
        SettingsCategory.audio ||
        SettingsCategory.streamOverlay ||
        SettingsCategory.shortcuts =>
          SettingsGroup.app,
        SettingsCategory.network ||
        SettingsCategory.storage ||
        SettingsCategory.storageNode =>
          SettingsGroup.connection,
        SettingsCategory.about || SettingsCategory.help => null,
      };
}

/// The rows of the NSFW section (`NsfwSection`), each on its own devices.
enum NsfwRow {
  /// This device's switch for channels: not on a phone with 18+ closed.
  channels,

  /// A computer's choice for the identity's phones.
  phones,

  /// A sideloaded Android phone's own.
  thisPhone,
}

/// What a row the F-Droid build may lack belongs to (`build_variant.dart`).
enum OnlineRow { gifSearch, twitch }

/// One findable setting: what the row is called, words people might type for
/// it, and the page it lives on.
class SettingsSearchEntry {
  final String label;
  final String keywords;
  final SettingsCategory category;

  /// A row of the NSFW section, where this device has it.
  final NsfwRow? nsfwRow;

  /// A row only a device with an earpiece shows (`hasEarpieceProvider`).
  final bool phoneOnly;

  /// A row only Dark and Light show: every other theme brings its own (#156).
  final bool fixedThemeOnly;

  /// A row the F-Droid build may lack (#56).
  final OnlineRow? onlineRow;

  /// A row no phone shows: only a computer is asked how long it sat idle (#109).
  final bool computerOnly;

  const SettingsSearchEntry(this.label, this.category, [this.keywords = ''])
      : nsfwRow = null,
        phoneOnly = false,
        onlineRow = null,
        fixedThemeOnly = false,
        computerOnly = false;

  const SettingsSearchEntry.nsfw(NsfwRow row, this.label, this.category, [this.keywords = ''])
      : nsfwRow = row,
        phoneOnly = false,
        onlineRow = null,
        fixedThemeOnly = false,
        computerOnly = false;

  const SettingsSearchEntry.phone(this.label, this.category, [this.keywords = ''])
      : nsfwRow = null,
        phoneOnly = true,
        onlineRow = null,
        fixedThemeOnly = false,
        computerOnly = false;

  const SettingsSearchEntry.computer(this.label, this.category, [this.keywords = ''])
      : nsfwRow = null,
        phoneOnly = false,
        onlineRow = null,
        fixedThemeOnly = false,
        computerOnly = true;

  const SettingsSearchEntry.fixedTheme(this.label, this.category, [this.keywords = ''])
      : nsfwRow = null,
        phoneOnly = false,
        onlineRow = null,
        fixedThemeOnly = true,
        computerOnly = false;

  const SettingsSearchEntry.online(OnlineRow row, this.label, this.category, [this.keywords = ''])
      : nsfwRow = null,
        phoneOnly = false,
        onlineRow = row,
        fixedThemeOnly = false,
        computerOnly = false;

  bool matches(String query) {
    final q = query.toLowerCase();
    return label.toLowerCase().contains(q) || keywords.contains(q);
  }
}

/// Every setting search can find. Each entry names the row as the page shows
/// it; a renamed row renames its entry here.
const List<SettingsSearchEntry> kSettingsSearchIndex = [
  SettingsSearchEntry('Display name', SettingsCategory.profile, 'name nickname'),
  SettingsSearchEntry('Status', SettingsCategory.profile, 'status what are you up to'),
  SettingsSearchEntry('About me', SettingsCategory.profile, 'bio description'),
  SettingsSearchEntry('Avatar', SettingsCategory.profile, 'picture photo image gif'),
  SettingsSearchEntry('Banner', SettingsCategory.profile, 'header image'),
  SettingsSearchEntry('Frame', SettingsCategory.profile, 'avatar frame border'),
  SettingsSearchEntry('Name colour', SettingsCategory.profile, 'color gradient username'),
  SettingsSearchEntry('Appear invisible', SettingsCategory.profile, 'offline hidden presence'),
  SettingsSearchEntry.online(OnlineRow.twitch, 'Twitch', SettingsCategory.profile, 'connection stream verified'),
  SettingsSearchEntry('Your art', SettingsCategory.profile, 'shop pack wear hollowpack'),
  SettingsSearchEntry('Supporter badges', SettingsCategory.profile, 'badge mark redeem code receipt'),
  SettingsSearchEntry('Password', SettingsCategory.security, 'app lock password encrypt files disk'),
  SettingsSearchEntry('Lock after', SettingsCategory.security, 'idle lock now timeout'),
  SettingsSearchEntry('Duress code', SettingsCategory.security, 'wipe panic'),
  SettingsSearchEntry('Recovery phrase', SettingsCategory.security, 'mnemonic 24 words seed'),
  SettingsSearchEntry('Backup file', SettingsCategory.security, 'export backup'),
  SettingsSearchEntry('Let restored backups join on their own', SettingsCategory.security, 'backup restore seven days approve phrase'),
  SettingsSearchEntry('Always relay calls', SettingsCategory.security, 'ip address privacy turn end-to-end encrypted restart'),
  SettingsSearchEntry('Direct connections with non-friends', SettingsCategory.security, 'ip address privacy turn relay p2p server members meeting restart'),
  SettingsSearchEntry('Help carry screen shares', SettingsCategory.security, 'peer media forwarding upload friends encrypted'),
  SettingsSearchEntry('Verified contacts', SettingsCategory.security, 'safety number verify'),
  SettingsSearchEntry('Blocked users', SettingsCategory.security, 'block unblock'),
  SettingsSearchEntry('Check a message proof', SettingsCategory.security, 'proof signature verify'),
  SettingsSearchEntry('Destroy my identity everywhere', SettingsCategory.security, 'delete wipe danger'),
  SettingsSearchEntry('Your devices', SettingsCategory.devices, 'phone laptop device revoke remove'),
  SettingsSearchEntry('Link another device', SettingsCategory.devices, 'link a device code sync new'),
  SettingsSearchEntry('Reset the device list', SettingsCategory.devices, 'ghost devices sign out'),
  SettingsSearchEntry('Sync check', SettingsCategory.devices, 'counts compare'),
  SettingsSearchEntry('Theme', SettingsCategory.appearance, 'dark light mode colour color custom midnight plum forest ember harbor sand rose meadow'),
  SettingsSearchEntry('New theme', SettingsCategory.appearance, 'custom colour color make edit palette background panels text accent'),
  SettingsSearchEntry('Add from a code', SettingsCategory.appearance, 'theme code import paste share HT1'),
  SettingsSearchEntry.fixedTheme('Accent color', SettingsCategory.appearance, 'colour hue'),
  SettingsSearchEntry('Background image', SettingsCategory.appearance, 'wallpaper'),
  SettingsSearchEntry('Darken', SettingsCategory.appearance, 'background image dim'),
  SettingsSearchEntry('Ambient light', SettingsCategory.appearance, 'ambient background glow'),
  SettingsSearchEntry('Show custom name colours', SettingsCategory.appearance, 'color gradient username'),
  SettingsSearchEntry('Window layout', SettingsCategory.appearance, 'dock classic'),
  SettingsSearchEntry('Messages', SettingsCategory.appearance, 'cozy compact density display'),
  SettingsSearchEntry('Avatars', SettingsCategory.appearance, 'chat shapes corners round circle square roundness picture server icon'),
  SettingsSearchEntry('Pictures and cards', SettingsCategory.appearance, 'chat shapes corners round square roundness photo video file link'),
  SettingsSearchEntry('Places', SettingsCategory.appearance, 'sidebar items dock rail hide hidden show home share archive conferences shop'),
  SettingsSearchEntry('Keep running when closed', SettingsCategory.appearance, 'tray minimize'),
  SettingsSearchEntry('Open full profiles', SettingsCategory.appearance, 'profile card expanded'),
  SettingsSearchEntry('Sticker packs', SettingsCategory.expressions, 'sticker pack hollow-pack import export save file order'),
  SettingsSearchEntry('Your GIFs', SettingsCategory.expressions, 'gif upload own animated favourite list'),
  SettingsSearchEntry('Your emotes', SettingsCategory.expressions, 'emote emoji custom rename'),
  SettingsSearchEntry('Interface', SettingsCategory.accessibility, 'zoom scale size bigger'),
  SettingsSearchEntry('Chat text', SettingsCategory.accessibility, 'font text size bigger'),
  SettingsSearchEntry('Side panels', SettingsCategory.accessibility, 'panel size'),
  SettingsSearchEntry('Reduce motion', SettingsCategory.accessibility, 'animation'),
  SettingsSearchEntry('Reduce transparency', SettingsCategory.accessibility, 'blur glass'),
  SettingsSearchEntry('Desktop notifications', SettingsCategory.notifications, 'toast permission test'),
  SettingsSearchEntry('Servers', SettingsCategory.notifications, 'server mentions mute channel'),
  SettingsSearchEntry('Wake-up service', SettingsCategory.notifications, 'push delivery unifiedpush fcm google ntfy'),
  SettingsSearchEntry('Muted conversations', SettingsCategory.notifications, 'unmute dm'),
  SettingsSearchEntry('Microphone', SettingsCategory.audio, 'mic input device'),
  SettingsSearchEntry('Hear yourself', SettingsCategory.audio, 'test microphone mic record'),
  SettingsSearchEntry('Noise suppression', SettingsCategory.audio, 'rnnoise dpdfnet background denoise'),
  SettingsSearchEntry('Voice enhancement', SettingsCategory.audio, 'eq compressor loud'),
  SettingsSearchEntry('Automatic level', SettingsCategory.audio, 'dynamic mode loudness leveler'),
  SettingsSearchEntry('Gain', SettingsCategory.audio, 'mic volume loud'),
  SettingsSearchEntry('Voice processing', SettingsCategory.audio, 'customize preset natural broadcast eq high-pass de-esser compressor limiter'),
  SettingsSearchEntry('Speaker', SettingsCategory.audio, 'output headphones'),
  SettingsSearchEntry('Camera', SettingsCategory.audio, 'webcam video'),
  SettingsSearchEntry('Camera resolution', SettingsCategory.audio, 'webcam video quality hd 480p 720p 1080p sharp size'),
  SettingsSearchEntry('Camera frame rate', SettingsCategory.audio, 'webcam video quality fps 30 60 smooth'),
  SettingsSearchEntry('Blur background', SettingsCategory.audio, 'webcam video camera blurred room privacy virtual hide'),
  SettingsSearchEntry('Check your camera', SettingsCategory.audio, 'webcam video test preview see myself picture'),
  SettingsSearchEntry.phone('Start calls on the speaker', SettingsCategory.audio, 'speakerphone loudspeaker earpiece hands-free call video headset'),
  SettingsSearchEntry('Call quality', SettingsCategory.audio, 'bitrate music hi-fi stereo'),
  SettingsSearchEntry('Send my voice', SettingsCategory.audio, 'push to talk ptt voice activity'),
  SettingsSearchEntry('Push-to-talk key', SettingsCategory.audio, 'ptt hotkey keybind'),
  SettingsSearchEntry('Ask before switching voice rooms', SettingsCategory.audio, 'switch voice room prompt confirm leave meeting'),
  SettingsSearchEntry.computer("Move me to the AFK room when I'm away", SettingsCategory.audio, 'afk idle inactive voice room move'),
  SettingsSearchEntry('Ringtone', SettingsCategory.audio, 'call sound'),
  SettingsSearchEntry('Sound effects', SettingsCategory.audio, 'sounds volume'),
  SettingsSearchEntry('Let others show me on their stream overlay', SettingsCategory.streamOverlay, 'stream overlay obs privacy streamer delete'),
  SettingsSearchEntry('Share my overlay images', SettingsCategory.streamOverlay, 'stream overlay obs images look'),
  SettingsSearchEntry('My overlay look', SettingsCategory.streamOverlay, 'pngtuber reactive image talking idle blink bounce effects'),
  SettingsSearchEntry('People on my overlay', SettingsCategory.streamOverlay, 'stream overlay obs people added'),
  SettingsSearchEntry('Run the overlay for OBS', SettingsCategory.streamOverlay, 'obs browser source link stream'),
  SettingsSearchEntry('Listen to my mic now', SettingsCategory.streamOverlay, 'overlay mic sensitivity solo stream'),
  SettingsSearchEntry('Customise with CSS in OBS', SettingsCategory.streamOverlay, 'css style obs custom'),
  SettingsSearchEntry('Keyboard shortcuts', SettingsCategory.shortcuts, 'keys hotkeys keybind'),
  SettingsSearchEntry('Relay', SettingsCategory.network, 'server domain self-host switch'),
  SettingsSearchEntry('Relay health', SettingsCategory.network, 'load bandwidth ram status'),
  SettingsSearchEntry('Hold my messages', SettingsCategory.network, 'offline delivery inbox files sender relay encrypted'),
  SettingsSearchEntry.online(OnlineRow.gifSearch, 'GIF rating', SettingsCategory.network, 'nsfw klipy content'),
  SettingsSearchEntry.nsfw(NsfwRow.channels, 'Show NSFW channels', SettingsCategory.network, 'nsfw adult 18 hidden age-restricted'),
  SettingsSearchEntry.nsfw(NsfwRow.phones, 'Allow NSFW on my phones', SettingsCategory.network, 'nsfw adult 18 phone server age-restricted'),
  SettingsSearchEntry.nsfw(NsfwRow.thisPhone, 'Allow NSFW on this phone', SettingsCategory.network, 'nsfw adult 18 server age-restricted'),
  SettingsSearchEntry.online(OnlineRow.gifSearch, 'Play GIFs automatically', SettingsCategory.network, 'animate data'),
  SettingsSearchEntry('Show link previews', SettingsCategory.network, 'link preview embed card hide invite'),
  SettingsSearchEntry('Previews for links I send', SettingsCategory.network, 'link preview embed card ip address paste'),
  SettingsSearchEntry.online(OnlineRow.gifSearch, 'Your own KLIPY key', SettingsCategory.network, 'gif api key proxy rate limit ip address search'),
  SettingsSearchEntry('Social preview proxy', SettingsCategory.network, 'x twitter tiktok embed proxy ip address'),
  SettingsSearchEntry('Storage used', SettingsCategory.storage, 'space disk clean clear'),
  SettingsSearchEntry('Download automatically', SettingsCategory.storage, 'auto download files off'),
  SettingsSearchEntry('Server media limit', SettingsCategory.storage, 'space cache photos videos files remove keep downloads budget'),
  SettingsSearchEntry('Image quality', SettingsCategory.storage, 'webp compression lossless'),
  SettingsSearchEntry('Data folder', SettingsCategory.storage, 'location path'),
  SettingsSearchEntry('Recordings', SettingsCategory.storage, 'record screen call video folder'),
  SettingsSearchEntry('Profiles', SettingsCategory.storage, 'switch identity folder'),
  SettingsSearchEntry('Connect a storage box', SettingsCategory.storageNode, 'storage node hollow-blobd blobd server backup offline files self-hosted setup token fingerprint'),
  SettingsSearchEntry('Box fingerprint', SettingsCategory.storageNode, 'storage box node key hollow-blobd compare'),
  SettingsSearchEntry('Test connection', SettingsCategory.storageNode, 'storage box node working answering check status address home network space limit'),
  SettingsSearchEntry('Who may use my storage box', SettingsCategory.security, 'storage node friends share offer picked left out address big files'),
  SettingsSearchEntry('Storage box offers from friends', SettingsCategory.security, 'storage node accept decline never ask ip address host'),
  SettingsSearchEntry('Updates', SettingsCategory.about, 'version update install check'),
  SettingsSearchEntry("What's new", SettingsCategory.about, 'changelog release notes'),
  SettingsSearchEntry('Earlier versions', SettingsCategory.about, 'downgrade older build rollback'),
  SettingsSearchEntry('Feedback', SettingsCategory.about, 'contact email support bug'),
  SettingsSearchEntry('Legal', SettingsCategory.about, 'privacy terms licenses'),
  SettingsSearchEntry('Emergency', SettingsCategory.help, 'get help emergency number 112 911 999 police ambulance fire call danger'),
  SettingsSearchEntry('Talk to someone now', SettingsCategory.help, 'crisis suicide suicidal self-harm self harm hurt myself depressed depression anxiety lonely talk helpline hotline mental health support'),
  SettingsSearchEntry('Someone threatens to share your photos', SettingsCategory.help, 'sextortion blackmail extortion nude nudes intimate images pictures revenge porn threat'),
  SettingsSearchEntry('Help for children and teens', SettingsCategory.help, 'child children kids teen teens youth young helpline 116 111 abuse bullying'),
  SettingsSearchEntry('Report a crime to the police', SettingsCategory.help, 'police crime report form stalking threat harassment'),
  SettingsSearchEntry('Someone sent you a link to child sexual abuse material', SettingsCategory.help, 'csam child abuse illegal content report link hotline'),
];
