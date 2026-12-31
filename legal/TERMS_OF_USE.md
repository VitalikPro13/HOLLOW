# Hollow: Terms of Use

**Last updated: January 1, 2027**

These Terms of Use ("Terms") govern your access to and use of the Hollow application and related services ("Services") provided by AnonListen ("we", "us", "our"). By using Hollow, you agree to these Terms. Hollow asks you to agree to them before you create, restore or link an identity.

## 1. What Hollow is

Hollow is a distributed, end-to-end encrypted communication application. Messages, calls, and files are encrypted on your device and can only be decrypted by the intended recipients. We operate relay infrastructure to facilitate connections between peers. The relay cannot access the content of your communications; it may temporarily hold end-to-end encrypted payloads in memory to complete delivery to offline recipients, and it stores no communications on disk.

## 2. Who can use Hollow

You must be at least 13 years old (or the applicable age of majority in your jurisdiction, whichever is higher) to use Hollow. By using Hollow, you represent that you meet this requirement.

If you are using Hollow on behalf of an organization, you represent that you have authority to bind that organization to these Terms.

A server's owner can mark it as NSFW (18+). Only join or use such a server if you are 18 or older. The people who manage a server can also mark single channels as NSFW. Current versions of Hollow hide those until you choose to see them, and ask you to do that only if you are 18 or older. On iPhone, and on Android when Hollow came from an app store, NSFW servers and channels stay hidden until you allow them from Hollow on a computer.

## 3. Your account

Your Hollow account is a cryptographic keypair generated on your device. You are responsible for safeguarding your recovery phrase (BIP-39 mnemonic). We cannot recover your account if you lose your recovery phrase. There is no "forgot password" mechanism because we do not have access to your credentials.

You are responsible for all activity that occurs under your account, including the security of your device.

## 4. Acceptable use

You agree to use Hollow only for lawful purposes and in a manner consistent with these Terms. You agree **not** to use Hollow to:

- Engage in any activity that violates applicable local, national, or international law
- Distribute child sexual abuse material (CSAM) or exploit minors in any way
- Coordinate, promote, or glorify terrorism or violent extremism
- Engage in targeted harassment, stalking, or threats of violence against individuals
- Distribute malware, viruses, or other harmful software
- Attempt to compromise, disrupt, or gain unauthorized access to Hollow's relay infrastructure or other users' devices
- Circumvent or attempt to circumvent the fair use limits or abuse-prevention measures described in Section 8
- Use automated means to create accounts, send messages, or interact with the Services in bulk
- Resell or sublicense Hollow in a manner that violates the applicable license terms

## 5. Content and conduct

### Your content

You own the content you create and share through Hollow. We do not claim any rights to your content.

Because Hollow uses end-to-end encryption, **we cannot access, review, moderate, or remove the content of your messages, calls, or files.** This is a property of the design. It is technically impossible for us to analyze or monitor what you create, send, or receive through Hollow.

### Server moderation

Individual Hollow servers are created and managed by their owners. Server owners may set their own rules and moderate their own communities. We are not responsible for the moderation practices of individual server owners.

### No tolerance for objectionable content or abuse

Hollow has no tolerance for objectionable content or abusive users. Anything Section 4 forbids counts as objectionable here, and so does content meant to threaten, demean or sexually harass another person.

### Reporting and blocking

If you become aware of any use of Hollow that violates these Terms, you may report it to us at **privacy@anonlisten.com**. Inside the app you can report a message or a user, and you can block a user. A report sends us only the reported account and the reason you picked. The message's text, its ID and its files stay on your device. Blocking hides that person's messages and your conversation with them on your device at once, and it sends our relay one anonymous count against the blocked account. Reports and block counts are stored only as counters per reported account, and the relay keeps no readable record of who filed a report or who blocked whom.

### How we enforce these Terms

We cannot read your messages, so we act on accounts, never on content. Where reports, block counts or other signals show that an account breaks these Terms, we may ban that account from the relays we operate. A count on its own never bans anyone automatically. An account named in repeated valid notices of infringement, including copyright notices, is banned from our relays. We act only on a notice that comes with evidence, and we can refuse three things: an account with its devices, a server, or a network address. A refused account's app says on every device that the relay does not accept it, and the relay drops the encrypted traffic it was holding for that account and its push tokens. Servers the account created are not refused with it. The members of a refused server see that it is not available on this relay. Their messages and files stay on their devices and stay readable, they can still leave the server or clear its messages, and their direct messages and other servers keep working. A ban reaches only the relays we operate. It does not touch the copy of Hollow on anyone's device (Section 6), and server owners keep moderating their own servers. A relay someone else runs sets its own rules, and Hollow says so when it shows that relay's refusal. Write to **privacy@anonlisten.com** to send us a notice.

## 6. Software ownership and your rights

Hollow is open-source software. The client application and core library are licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0-only)**. The relay server is licensed under the **MIT License**. The full license texts are available in the source repository.

For commercial use without AGPL obligations (proprietary modifications, embedding, or enterprise deployments), a separate commercial license is available. Contact **collab@anonlisten.com**.

The Hollow name and logo are trademarks of AnonListen (Vitalii Rovinskyi). The logo files are under the same open-source license as the app, but that license gives you no right to present another app or service as Hollow.

**You own your copy of Hollow.** Once you download Hollow, it is yours. We cannot remotely disable, lock, or revoke your installed copy of the application. Your data, your keys, and your messages belong to you, not to us. Owning your copy does not change the rules in Section 4, which apply to everything you do with Hollow.

### Art from the Hollow shop

Hollow shows art from the [Hollow shop](https://shop.anonlisten.com). You buy a piece on the artist's own Ko-fi page, outside Hollow, under the shop's own terms and refunds pages, which the piece's window in the app links to. Under EU consumer law you can usually cancel an online purchase within 14 days. For a digital item delivered at once, that right ends when delivery begins, provided you agreed to the immediate delivery and to losing the right. In the app you give that agreement by ticking the box beside Buy on Ko-fi before you pay, separately for each piece. Hollow installed from an app store shows no prices and no way to buy.

## 7. Privacy

Your privacy is fundamental to Hollow's design. Please review our [Privacy Policy](PRIVACY_POLICY.md) for details on what data exists and how it is handled.

In summary: we cannot access the content of your communications, we do not collect telemetry or analytics, and we do not require any personally identifying information to create an account.

## 8. Service availability

Hollow is provided on an "as is" and "as available" basis. We may:

- Interrupt Services for maintenance, upgrades, or security updates
- Modify, suspend, or discontinue any part of the Services at any time
- Update the application to improve functionality or security

We will make reasonable efforts to maintain service availability but do not guarantee uninterrupted access.

### Fair use limits

To keep the shared relay infrastructure available to everyone, we apply technical fair-use measures per IP address. These currently include caps on simultaneous connections and on the rate of new connections, and fair sharing of the relay's network capacity whenever it is saturated, so that no single connection can crowd out others. There is no data volume quota, so you are never disconnected for the amount of data you transfer, and none of these measures affect your account, your keys, or your data. In practice, ordinary messaging uses a negligible amount of relay capacity, and voice and video calls and file transfers between friends are designed to go directly between their devices, or through a storage box one of them runs. The relay's TURN service carries traffic only between Hollow clients; it cannot be used to reach other hosts. We may adjust these measures over time to preserve service quality.

## 9. Disclaimers

**THE SERVICES ARE PROVIDED "AS IS" AND "AS AVAILABLE" WITHOUT WARRANTIES OF ANY KIND, WHETHER EXPRESS, IMPLIED, OR STATUTORY.** We disclaim all warranties, including but not limited to warranties of merchantability, fitness for a particular purpose, title, and non-infringement.

We do not warrant that the Services will be uninterrupted, error-free, secure, or free of viruses or other harmful components. We do not warrant the accuracy, completeness, or reliability of any content transmitted through the Services.

**You use Hollow at your own risk.** You are solely responsible for the content you create, send, and receive, and for compliance with all applicable laws in your jurisdiction.

## 10. Limitation of liability

**TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW, ANONLISTEN AND ITS AFFILIATES, OFFICERS, EMPLOYEES, AND AGENTS WILL NOT BE LIABLE FOR ANY INDIRECT, INCIDENTAL, SPECIAL, CONSEQUENTIAL, OR PUNITIVE DAMAGES, OR ANY LOSS OF PROFITS OR REVENUE, WHETHER INCURRED DIRECTLY OR INDIRECTLY, OR ANY LOSS OF DATA, USE, GOODWILL, OR OTHER INTANGIBLE LOSSES, ARISING FROM:**

- Your use of or inability to use the Services
- Any unauthorized access to or alteration of your data or transmissions
- Any conduct or content of any third party using the Services
- Any content obtained from or through the Services

**OUR AGGREGATE LIABILITY FOR ALL CLAIMS RELATING TO THE SERVICES SHALL NOT EXCEED TEN EUROS (€10).**

## 11. Indemnification

You agree to indemnify, defend, and hold harmless AnonListen from any claims, damages, losses, liabilities, costs, and expenses (including reasonable legal fees) arising from your use of the Services or your violation of these Terms.

## 12. Stopping use

You may stop using Hollow at any time by deleting the application from your device. This removes all locally stored data. No account deletion request is needed; there is no account on our servers to delete.

## 13. Governing law and disputes

These Terms are governed by the laws of the European Union and the Republic of Poland, without regard to conflict of law principles.

Any disputes arising from these Terms or your use of the Services shall be resolved exclusively in the competent courts of Poland.

## 14. Mere conduit status

Hollow's relay infrastructure operates as a "mere conduit" within the meaning of the EU Digital Services Act (Article 4). The relay:

- Does not initiate the transmission of information
- Does not select the receiver of the transmission
- Does not select or modify the information contained in the transmission

Where the relay temporarily holds encrypted payloads in memory to complete delivery to offline recipients, this storage is automatic, intermediate, and transient. It occurs solely to carry out the transmission requested by the sender, the payloads remain end-to-end encrypted and unreadable to us, and they are deleted upon delivery or upon expiry of a short retention window.

All content passing through the relay is end-to-end encrypted and opaque to us.

## 15. Changes to these Terms

We may update these Terms from time to time. Changes will be posted with an updated "Last updated" date. Material changes will be communicated through the application, which asks you to agree to them before you go on. Your continued use of Hollow after changes constitutes acceptance of the updated Terms.

## 16. Severability

If any provision of these Terms is found to be unenforceable or invalid, that provision will be limited or eliminated to the minimum extent necessary, and the remaining provisions will remain in full force and effect.

## 17. Entire agreement

These Terms, together with the Privacy Policy, constitute the entire agreement between you and AnonListen regarding your use of the Services.

## Contact

If you have questions about these Terms:

- **Email:** privacy@anonlisten.com
- **Website:** [anonlisten.com](https://anonlisten.com)
