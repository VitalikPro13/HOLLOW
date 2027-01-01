# Hollow: Privacy Policy

**Last updated: January 1, 2027**

Hollow is built on one principle: your conversations are yours. We cannot read your messages, listen to your calls, or identify you. This policy explains what data exists, where it exists, and what we can and cannot access.

## The short version

- We **cannot** read your messages or files: everything is end-to-end encrypted.
- We **do not** collect analytics, telemetry, or usage data. (The relay keeps a few aggregate figures in memory for display, such as how many people are online and anonymous totals of how often its safety limits were reached. None of them is per user, and they are lost on restart.)
- We **do not** require an email, phone number, or any real identity to create an account.
- We **do not** store your messages on disk on any server. To deliver messages sent while you are offline, the relay can hold end-to-end encrypted payloads in memory for a limited time (3 days by default, adjustable). It cannot read them, and they are deleted on delivery or expiry.
- We **do not** sell, rent, or monetize your data in any way.

## How Hollow works

Hollow is a fully distributed, encrypted communication platform. There is no central server that stores your data. Instead:

- **Your identity** is a cryptographic keypair (Ed25519) generated on your device from a BIP-39 mnemonic phrase. We never see or store this keypair.
- **Messages** are end-to-end encrypted using the Olm/Double Ratchet protocol (for direct messages) and OpenMLS (for group/server channels). Only the intended recipients can decrypt them.
- **Voice and video calls** run over WebRTC, directly between devices or through a TURN server, and are encrypted between the participants (DTLS-SRTP), with an extra end-to-end layer (SFrame, AES-128-GCM) on voice, camera video and the picture of a screen share. The sound of a screen share normally has that layer too when both people use Hollow 0.15.3 or newer on Windows or Linux and no media forwarder carries the share to the viewer. Otherwise that sound is protected only by the encrypted connection between the two devices (DTLS). Call content never passes through our infrastructure in a readable form.
- **Files** are end-to-end encrypted and sent between devices, directly or through the relay. In direct messages they can also go through a storage box that you or a friend runs (see [Storage boxes](#storage-boxes)). The sender and everyone who opens or downloads a file keep a complete copy on their devices. In servers, each device keeps other people's files only up to a limit, 25 GB on a computer and 10 GB on a phone unless you set another, and past it removes the ones you haven't opened for longest. In servers with 6 or more members, files other than images are also backed up as encrypted fragments spread across members' devices; a device holding fragments sees only encrypted data. Files in restricted channels are never backed up this way.
- **Profile backgrounds.** When you open the profile card of someone who has a background picture, your app may ask that person, or people who share a server with both of you, for the picture. Whoever is asked can tell that you opened the card.
- **Where your history begins** can be seen by other members. When a device has cleared a server's messages, keeps only a limited window of history, or joined a server late, its answers to other members' catch-up requests say which message its copy of a channel starts from. Their devices can tell from this that your history on that device begins later, but not what any cleared messages said.
- **All local data** is stored in an encrypted database (SQLCipher) on your device.

## What the relay server does

Hollow uses a WebSocket relay server for signaling and message routing. The relay routes end-to-end encrypted data between peers. It cannot decrypt anything it carries, and it writes nothing about you or your activity to disk. The only thing the relay ever persists is the anonymous counter of reports and blocks described in "In-app reporting and blocking" below. Its operator's list of refused servers, accounts and networks is the one other file about users on the relay machine (see "Refused servers, accounts and networks" below).

**What the relay processes in transit (not stored):**

- Encrypted message payloads (opaque binary blobs that the relay cannot decrypt)
- Cryptographic peer IDs (not tied to any real-world identity)
- Room membership for active connections: which device IDs are in which rooms (held in memory only, lost on restart). Room identifiers are opaque, but this lets the relay tell which devices belong to one person and which devices share a conversation
- Each identity's roster, the signed list of the devices that belong to it, so the relay knows which devices may collect that identity's offline messages (held in memory only, carried across relay updates like the buffers below)
- Temporary display nicknames, if you claim one (held in memory only, released when you disconnect)
- The version number of your Hollow app, which every login sends so the relay can turn away apps too old to work with it

**Offline delivery (in-memory, encrypted).** To deliver messages sent while you are offline, the relay can hold end-to-end encrypted payloads in memory for a limited time, 3 days by default. You can adjust or disable this for your own messages in Settings, and server owners can disable it for their channels. These buffers contain only ciphertext the relay cannot read, are subject to small volume caps, and are deleted on delivery or expiry. They exist only in the relay's memory. When we update the relay software, the running process hands them to its replacement in memory, so an update does not lose them. They are never written to disk, and they are gone if the server reboots or loses power. The server runs without swap and without crash dumps, so its memory cannot spill onto its disk. The buffer is a convenience, not a requirement. If the relay never held a message, you still receive it directly from your peers when you are both online.

**Fair-use accounting (in-memory).** To keep the relay usable for everyone and to keep it from running out of memory, it keeps a few counters in memory. Per IP address, it counts simultaneous connections and the rate of new connections. Per connected session, it counts how much work the session's traffic causes the relay (messages, the deliveries they lead to, and signature checks), and it estimates how many different devices the session contacts without sharing a conversation with them. Per connection, it counts how much data is waiting to be sent. None of them measures how much you send over time, and none caps it. A connection that would overload the relay is closed and asked to reconnect a moment later. The session and connection counters are kept under labels the relay makes from device IDs and addresses with a secret that exists only in its memory, so the counters name no device, address or conversation. All of these counters stay in memory, are never written to disk or to logs, are not carried across relay updates, and are lost on restart. The relay publishes only anonymous totals, such as how often these limits were reached. When the relay's network link is saturated, capacity is shared fairly between client addresses by the operating system's network queue; this involves no per-user accounting and records nothing.

**Push notification tokens (mobile).** If you use Hollow on Android or iOS, the relay holds your device's push token in memory only (never on disk) so it can send a wake signal when a message arrives while the app is closed. It also holds the notification settings you changed from the default (servers and channels you muted or set to mentions only, and the device IDs of people whose DMs you muted), so it can skip the pushes you turned off. Both are carried across relay updates the same way as the buffers above and are gone when the server reboots. See "Push notifications (mobile)" below. If your phones hide NSFW servers, your computer also sends the relay the list of those servers, so the relay can skip their notifications while your phone is asleep. From this list the relay can tell which of your servers are marked NSFW.

**Refused servers, accounts and networks.** When a notice with evidence shows that a server, an account or a network broke the relay's Terms of use, we can refuse it on the relays we operate. The list sits in a file on the relay machine and holds only the server IDs, account IDs and network addresses we refused, each with at most our own reference number for the notice, never the notice itself or its reasons. The relay holds it in memory and writes no record of who it turned away or when. If your account is refused, the relay also drops the encrypted traffic it was holding for your devices and their push tokens, and your app says this relay does not accept the account. A refused server's members keep everything already on their devices. The relay shows how many entries of each kind it holds only when its operator turns that on, which is off by default, and never shows which entries they are. A self-hosted relay keeps its own list under its operator's own rules.

**What the relay does NOT have access to:**

- Message content, file content, or call content
- Your IP address in application logs (the relay does not log IP addresses; they are used only transiently in memory for the fair-use counters above)
- Your real name, email, phone number, or any identifying information
- What your servers and channels are called, who the people behind the device IDs are, or what anyone says (room identifiers are opaque; the relay sees only which device IDs share a room)
- Any historical data; apart from the temporary encrypted offline-delivery buffers above, the relay retains nothing after delivery, and no record of user activity is ever written to disk

## TURN relay server

Calls and transfers with people who aren't your friends, and calls where a direct connection cannot be set up (for example behind a strict network), are relayed through a TURN server. The TURN server handles only encrypted data and cannot decrypt call content. It runs with logging disabled, so no session metadata, IP addresses, or bandwidth data is recorded.

## Storage boxes

A storage box is a program that a person runs on their own server, NAS or computer. You don't need one to use Hollow, and we don't run any.

**What a box holds.** When you connect a box of your own, your app copies every file you send in direct messages and in Saved messages to it. Your app encrypts each copy before it leaves your device, and the box never gets the key. Neither the box nor anyone with access to the machine, such as the company that hosts it, can open a file or learn its name or who it is for. A copy stays until you delete the message for everyone, or until the box is full and drops its oldest files to make room. Files you send in servers are never copied to a box.

**What the person who runs it can see.** A box sees the IP address of every device that uploads to it or downloads from it, roughly how large each file is, and when it was uploaded or downloaded. The program doesn't write addresses to its log, but the person who runs the box, and the company that hosts the machine if there is one, can still see who connects to it.

**A friend's box is your choice.** A friend can offer you their box, and your app uses it only if you accept. You can answer each offer yourself, or accept or refuse all of them in Settings › Security, and your friend sees the answer. You can stop using a box later in your friend's profile. Once you accept, your app downloads files that friend sent you straight from the box, including the ones it downloads by itself. The box then sees your IP address, even with **Always relay calls** on. When you offer your own box to a friend, their app gets its address.

**Our relay doesn't see these transfers.** They go straight between a device and the box. The relay only carries the message the file belongs to, end-to-end encrypted like any other.

## Who can see your IP address

The relay you use sees your IP address, as any server you connect to does. It keeps it in memory only and never writes it to a log.

If your relay runs a media forwarder for screen shares, the forwarder sees the same address, and it may also see a public IPv6 address of your device, which can differ from the one your relay connection uses. It never learns the private addresses of your home or office network.

Calls, voice channels, meetings, screen shares and file transfers can also connect two people's devices directly, and a direct connection shows each side the other's IP address. Who that can be depends on two settings in Settings › Security:

- With the default settings, only your friends and your own devices connect to you directly. Everyone else, such as other members of your servers and people in a meeting, connects through the relay and sees only the relay's address.
- With **Always relay calls** on, your friends connect through the relay too, so no one you talk to sees your IP address. The one exception is a friend's storage box you agreed to use, which still sees it when you download from it.
- With **Direct connections with non-friends** on, your app sends your address to the people you connect with in servers and meetings, so they can see your IP address even if they left the setting off. The connection goes direct only when both of you turned it on.

To find a direct route, the app asks a STUN server how your address looks from the internet. The only STUN server Hollow uses is your relay's own, so no outside company is asked.

Outside calls and transfers, the site behind a link you share sees your IP address when your app builds its preview (see [Link previews](#link-previews)), and so does KLIPY if you search for GIFs with your own API key.

## Push notifications (mobile)

On Android and iOS, Hollow uses Firebase Cloud Messaging (Google) and the Apple Push Notification service to wake the app when a message arrives while it is closed. What this means for your data:

- Push payloads **never contain message content**. A wake tells your device who wrote and, for a server message, which server and channel and whether you were mentioned. All of that is encrypted to a key only your device holds. The actual message is fetched in encrypted form and decrypted on your device.
- Google and Apple can see that your device received a push notification and when. They cannot see who it is from, which server or channel it is about, or whether you were mentioned. They also cannot tell which notifications belong to the same conversation, because your phone groups them and replaces older banners itself.
- On Android you can choose a UnifiedPush app, such as ntfy, to receive wakes instead of Google. The server that app uses then sees your IP address and when a wake arrives for you, but not who wrote or where.
- If a push is not encrypted to your device, is a copy of one your device already received, or is more than a day old, Hollow ignores it. On iPhone the first two kinds show nothing at all, and a push more than a day old shows only a plain "New message" banner. On a device still running Hollow 0.12.1, wakes carry these IDs unencrypted until the app updates.
- The relay holds your device's push token in memory only; it is never written to disk.

Desktop platforms do not use any push service. Notifications on desktop are generated entirely locally.

## In-app reporting and blocking

- **Blocking** hides the person on your device. Your block list is stored only on your device in the encrypted database, and it is never sent to us. When you block someone, your device also sends the relay one anonymous count: the blocked account's peer ID with the category "blocked". The relay adds it to that account's total exactly as it counts a report, described next, so it holds a number per blocked account and never a list of whom you blocked. Unblocking sends nothing.
- **Reporting** a user sends the reported account's cryptographic peer ID and a category (e.g., spam, harassment) to the relay. Reporting a message sends the same two things about the person who wrote it; the message's text, its ID and its files never leave your device. The relay stores a count of reports per reported account and category. So that the same report is not counted twice, it also stores a one-way fingerprint of each report, keyed with a secret that exists only in the relay's memory and is never written to disk. Without that secret the fingerprint reveals nothing about who filed the report, so a copy of the disk cannot be used to check who reported whom. When the relay restarts for an update, the secret is handed over in memory; after a reboot the relay starts with a new one. Your report reaches the relay over your own connection, but the relay does not store who sent it. No message content is (or can be) included in a report; we cannot decrypt any conversation.

## Infrastructure and hosting

Our relay infrastructure is hosted by OVHcloud SAS (France), subject to EU jurisdiction and GDPR. OVH operates our servers as opaque workloads. They do not inspect, analyze, or store the content passing through them.

**What our hosting provider can see:**

- That a server process is running on the VPS
- Network traffic volume (but not content; all traffic is TLS-encrypted)
- Standard VPS operational metrics (CPU, memory usage)

**What our hosting provider cannot see:**

- Message content (end-to-end encrypted before reaching the relay)
- User identities (cryptographic peer IDs have no link to real identities)
- Conversation metadata (which users talk to which other users)

## Twitch integration (optional)

If a server owner enables Twitch verification, members who choose to verify will complete a standard OAuth flow with Twitch. During this process:

- Hollow temporarily receives an OAuth access token to verify your Twitch follow/subscription status.
- This token is used once for verification and is not stored by Hollow's infrastructure.
- The server owner's Twitch channel name and your verification status are stored locally on your device.
- We do not store any Twitch data on our servers.

Your use of Twitch is governed by [Twitch's own privacy policy](https://www.twitch.tv/p/en/legal/privacy-policy/).

The F-Droid version does not connect to Twitch. To join a server that checks new members there, join it from Hollow on a computer linked to your identity.

## Game showcase (optional)

If you add game cards to your profile showcase, your game search queries are sent through our web server to the IGDB game database (operated by Twitch) and, for some games, Steam's public store data, to fetch game details and artwork. Your device never contacts IGDB or Steam directly, and these lookups happen only while you are editing your own profile. Search terms travel in the request body rather than the URL, so they do not appear in standard web-server access logs, and the request carries no Hollow identity; a search can never be linked to your account. Our server keeps an anonymous cache of game data and search terms (never who searched, or from where) so repeated searches don't reach IGDB at all. The resulting artwork is embedded into your encrypted profile data, and people who view your profile never contact IGDB, Steam, or our web server.

## Emote and GIF search (optional)

Hollow's emote picker can search the FrankerFaceZ emote catalog, and its GIF picker searches the KLIPY GIF library. Both searches go through our web server, which acts as a caching proxy. Your device never contacts FrankerFaceZ, KLIPY, or their content networks directly, and these lookups happen only while you are actively browsing a picker. The same rules as the game searches above apply. Search terms travel in the request body, the request carries no Hollow identity, and our server keeps an anonymous cache of terms and results so repeated searches never reach the provider. The requests our server does forward to KLIPY carry a freshly generated random identifier each time, stored nowhere. KLIPY sees an unlinkable stream of queries coming from our server, never your IP address or search history. The proxy's source code is published in the Hollow repository, so these claims are auditable.

When you pick an emote or GIF, your device downloads the image once through the same proxy and re-encodes it locally; from then on it travels inside your end-to-end encrypted messages like any other media. People who receive your messages never contact our web server, FrankerFaceZ, or KLIPY; receiving a message triggers no network request to anyone.

**Using your own KLIPY API key.** Settings › Network lets you enter your own KLIPY API key, which turns off the proxy for GIF search. Your device then contacts KLIPY and its content network directly, and KLIPY sees your IP address and your searches, tied together by your key. We describe this in the setting itself, because it is a trade rather than an upgrade. It is off by default and nothing about it changes the rule above: a picked GIF is still re-encoded locally and still travels as encrypted bytes, and people who receive your messages still make no network requests. The same applies if you point Hollow at your own self-hosted copy of the proxy.

## Link previews

When you type or paste a web link into the message box, your device fetches that page once and reads its title, description and preview image to build the card you see above the send button. Unlike the searches described above, this request does not go through our web server at all. It goes straight from your device to the site, so we never see which links you share. The site sees an ordinary visit from your IP address, the same as if you had opened the link in a browser, and the request identifies itself as `HollowBot` with a link to [a page explaining what it is](https://anonlisten.com/bot) so site operators can recognise or block it.

**The card is sent, not fetched.** The title, description and a downscaled thumbnail are embedded in your end-to-end encrypted message and travel with it. People who receive your message render the card from those bytes and make **no request to the linked site at all**, not on receipt, not on display. Without that, posting a link into a busy channel would quietly report every reader's IP address to whoever controls that URL. One person sharing a link means exactly one fetch, no matter how many people read it.

**Posts on X and TikTok.** Those sites serve nothing useful to a preview fetch, so links to them are looked up through a public, key-free read-only API instead (FxEmbed for X, TikTok's own oEmbed endpoint). Those services read the post on their end, so X does not see your address for the post's text. Your device does still download the preview image from the site's own image servers, which does show your address there, as visiting the post would. What is new is that the operator of that lookup service can see that some address asked about some post. It carries no Hollow identity and nothing is stored on our side, because our side is not involved.

**Turning it off, or adding a hop.** To stop these requests, turn off Previews for links I send in Settings › Network. Your device then never opens a link you paste to build a card. The Show link previews switch beside it only hides cards in your chats. The same page lets you route those X and TikTok lookups through a service of your choosing if you would rather the upstream never saw your address; it is empty by default, which means direct.

**Videos.** A preview card for a video post shows a play button. Tapping it either plays the video in place, which downloads it from the host, or opens the page in your browser. Either way it happens only because you tapped it. Nothing about a video card loads or plays on its own, and the play button can only ever reach the address the sender's own app found, because that address is covered by the message's signature.

## Law enforcement and government requests

Because Hollow is designed with privacy by design, our ability to respond to data requests is inherently limited:

- We **cannot** provide message content. We do not have encryption keys and messages are not stored on our servers.
- We **cannot** identify users. Accounts are cryptographic keypairs with no link to real-world identity.
- We **cannot** provide conversation history. No readable message history exists on our infrastructure. The temporary offline-delivery buffer holds only end-to-end encrypted payloads, in memory, that we have no keys to decrypt.
- We **cannot** provide metadata about who communicates with whom. The relay does not maintain or log this information persistently.

The only user-related records our infrastructure keeps on disk are the abuse-report counter described above (the peer IDs of reported or blocked accounts with their counts, and the keyed fingerprints) and the list of refused servers, accounts and networks. Neither contains message content or communication metadata, and the counter has no readable record of who filed a report or who blocked whom.

We will comply with valid, binding court orders issued under applicable law (the European Union and Poland). We will notify affected users of any requests unless legally prohibited from doing so. We will challenge overbroad or legally questionable requests.

If we receive any government or law enforcement requests, we will publish a transparency report documenting them.

## Data stored on your device

Hollow stores the following data locally on your device in an encrypted database:

- Your cryptographic identity (keypair, mnemonic-derived)
- Your profile information: display name, avatar, and status (all optional)
- Message history for your conversations
- Encryption keys for your active sessions
- Server membership and channel data
- Downloaded files and media

This data never leaves your device in an unencrypted form, and it is kept out of iCloud and Android device backups. If you delete the Hollow application, this data is removed from your device.

Call and screen recordings you make on a computer are ordinary video files in your Videos folder (Movies on a Mac), under Hollow Recordings, and Hollow does not encrypt them. Erasing an identity also deletes the recordings made with it; recordings from other profiles on the same computer, and anything else in that folder, stay.

A picture, video or other file you save from a chat is an ordinary copy outside Hollow's encrypted storage, for example in Photos on an iPhone or in a folder you picked. Hollow does not encrypt that copy, and erasing your identity does not delete it. If that place syncs to a cloud service such as iCloud, the copy goes there too.

## Third-party services

Hollow does not integrate with any analytics, advertising, or tracking services. Hollow is a native desktop and mobile application; it does not use cookies or any web-based tracking technology.

The Get help page in Settings, which lists emergency numbers and help services for your country, uses a list that ships with the app. Opening it sends nothing, and a service's page opens in your browser only when you tap it.

The only third parties Hollow ever communicates with are the ones described in this policy: Google/Apple push services on mobile (wake signals only, no content) and, only if you choose to use the corresponding optional features, Twitch (verification), IGDB/Steam via our proxy (game showcase), FrankerFaceZ/KLIPY via our proxy (emote and GIF search), KLIPY directly if you supply your own API key, or a storage box you connected or accepted from a friend (see [Storage boxes](#storage-boxes)). Sharing a web link also contacts that link's own site directly to build its preview card, unless you turn link previews off (see [Link previews](#link-previews)). Calls and file transfers use no outside service to find a direct route, only your relay's own STUN server. The app also fetches three files from our website, anonlisten.com, whichever relay you use. It checks for service notices when it starts and every minute while it runs, for updates every two hours on a computer, and for news when the news card first loads. An iPhone also checks for updates when that card loads. These requests carry nothing that identifies you in Hollow. No Android version checks for updates. The F-Droid version asks you before it fetches notices and news, and fetches neither until you say yes. You can change your answer in Settings, Network. That version also has no GIF, emote or game search, no shop and no Twitch connection. The site is hosted by Hostinger, which sees your IP address as any web host does.

If you download Hollow from a third-party platform (e.g., GitHub), that platform's own privacy policy governs your interaction with their service.

## Children's privacy

Hollow does not knowingly collect information from children under the age of 13. Since Hollow does not collect personal information from any user, there is no age-specific data collection to address. Users must be at least 13 years old (or the applicable age of majority in their jurisdiction) to use Hollow, as outlined in our Terms of Use.

## Changes to this policy

We may update this privacy policy from time to time. Changes will be posted with an updated "Last updated" date. Material changes will be communicated through the application. Your continued use of Hollow after changes constitutes acceptance of the updated policy.

## Contact

If you have questions about this privacy policy or Hollow's privacy practices:

- **Email:** privacy@anonlisten.com
- **Website:** [anonlisten.com](https://anonlisten.com)
