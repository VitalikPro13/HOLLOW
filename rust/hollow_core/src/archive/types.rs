use serde::{Deserialize, Serialize};

/// The format new archives are written in: 2, the domain-tagged signature. Format 1
/// (0.13 and before) still opens and verifies, so an archive saved then stays readable.
pub(crate) const ARCHIVE_WRITE_FORMAT: u32 = 2;

/// What the archive signature signs for `format_version`: format 1 signed the bare
/// content hash (C-OLM-07), format 2 tags it. None for a format this build cannot read.
pub(crate) fn archive_signed_bytes(format_version: u32, content_hash: &[u8; 32]) -> Option<Vec<u8>> {
    match format_version {
        1 => Some(content_hash.to_vec()),
        2 => Some([&b"hollow-archive1\0"[..], content_hash].concat()),
        _ => None,
    }
}

/// What to export.
pub(crate) enum ArchiveTarget {
    Dm {
        peer_id: String,
    },
    Channel {
        server_id: String,
        channel_id: String,
        channel_name: Option<String>,
    },
    Server {
        server_id: String,
        server_name: String,
        channels: Vec<(String, String)>, // (channel_id, channel_name)
    },
}

/// Channel info entry for multi-channel (server) archives.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ArchiveChannelInfo {
    pub channel_id: String,
    pub channel_name: String,
    pub message_count: u32,
    /// Where the exporting device's history of this channel began, when it knew it lacked
    /// the start (see [`ArchiveManifest::history_from`]).
    #[serde(default, deserialize_with = "lenient_history_from", skip_serializing_if = "Option::is_none")]
    pub history_from: Option<i64>,
    #[serde(default, deserialize_with = "lenient_history_reason", skip_serializing_if = "Option::is_none")]
    pub history_reason: Option<String>,
    /// The exporting device's last check of this channel (see
    /// [`ArchiveManifest::history_checked_from`]).
    #[serde(default, deserialize_with = "lenient_check", skip_serializing_if = "Option::is_none")]
    pub history_checked_from: Option<i64>,
    #[serde(default, deserialize_with = "lenient_check", skip_serializing_if = "Option::is_none")]
    pub history_checked_at: Option<i64>,
}

/// As [`lenient_history_from`] for a check date, except an unreadable one reads as none:
/// a check is never stated on a field this build cannot read.
fn lenient_check<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(d)?.and_then(|v| v.as_i64()))
}

/// A check line from an archive as Dart may show it: both dates or neither, `from` no
/// later than `at`, both inside the range Dart can format and no later than a day past
/// the archive's own export time.
pub(crate) fn shown_check(from: Option<i64>, at: Option<i64>, export_timestamp: i64) -> (Option<i64>, Option<i64>) {
    let latest = MAX_SHOWN_HISTORY_MS.min(export_timestamp.saturating_add(HISTORY_PAST_EXPORT_MS));
    match (from, at) {
        (Some(from), Some(at)) if from >= 1 && from <= at && at <= latest => (Some(from), Some(at)),
        _ => (None, None),
    }
}

/// The reasons a viewer names; any other a manifest carries shows as [`OTHER_HISTORY_REASON`].
const SHOWN_HISTORY_REASONS: [&str; 4] = ["cleared", "joined_later", "window", "retention"];
pub(crate) const OTHER_HISTORY_REASON: &str = "other";
/// Dart's `DateTime` range in milliseconds: a date past it would throw in the viewer.
const MAX_SHOWN_HISTORY_MS: i64 = 8_640_000_000_000_000;
/// How far past its own export time a statement's date may sit (a clock a little ahead).
const HISTORY_PAST_EXPORT_MS: i64 = 24 * 60 * 60 * 1000;
/// What a `history_from` / `history_reason` this build cannot read loads as: never written,
/// and shown as reason "other" with no date. Absent would read as no statement.
const UNREADABLE_HISTORY_FROM: i64 = i64::MIN;
const UNREADABLE_HISTORY_REASON: &str = "\u{0}unreadable";

/// An archive is evidence, so a statement field this build cannot read (a float, a
/// string, a number past i64) loads as unreadable rather than refusing the whole archive;
/// the signature still covers the raw bytes.
fn lenient_history_from<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(d)?.map(|v| v.as_i64().unwrap_or(UNREADABLE_HISTORY_FROM)))
}

/// As [`lenient_history_from`], for the reason.
fn lenient_history_reason<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(d)?.map(|v| match v {
        serde_json::Value::String(r) => r,
        _ => UNREADABLE_HISTORY_REASON.to_string(),
    }))
}

/// A history statement from an archive (someone else's file) as Dart may show it: a reason
/// from the allowlist or "other", a date only inside the range Dart can format and no later
/// than a day past the archive's own export time. A field the loader could not read shows
/// as "other" with no date. `None` when the archive states nothing.
pub(crate) fn shown_history(from: Option<i64>, reason: Option<&str>, export_timestamp: i64) -> (Option<i64>, Option<String>) {
    if from.is_none() && reason.is_none() {
        return (None, None);
    }
    if from == Some(UNREADABLE_HISTORY_FROM) || reason == Some(UNREADABLE_HISTORY_REASON) {
        return (None, Some(OTHER_HISTORY_REASON.to_string()));
    }
    let reason = reason
        .filter(|r| SHOWN_HISTORY_REASONS.contains(r))
        .unwrap_or(OTHER_HISTORY_REASON);
    let latest = MAX_SHOWN_HISTORY_MS.min(export_timestamp.saturating_add(HISTORY_PAST_EXPORT_MS));
    let from = from.filter(|ms| (1..=latest).contains(ms));
    (from, Some(reason.to_string()))
}

/// File attachment inclusion mode.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileMode {
    Full,
    ImagesOnly,
    Placeholder,
}

impl FileMode {
    pub fn from_str(s: &str) -> Self {
        match s {
            "full" => FileMode::Full,
            "images_only" => FileMode::ImagesOnly,
            _ => FileMode::Placeholder,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            FileMode::Full => "full",
            FileMode::ImagesOnly => "images_only",
            FileMode::Placeholder => "placeholder",
        }
    }
}

// ── Zip-level structures ────────────────────────────────────────

/// Top-level archive metadata (`manifest.json`).
#[derive(Serialize, Deserialize)]
pub(crate) struct ArchiveManifest {
    pub format_version: u32,
    pub archive_type: String, // "dm", "channel", or "server"
    pub exporter_peer_id: String,
    pub export_timestamp: i64, // millis since epoch
    pub message_count: u32,
    pub file_mode: String, // "full" / "images_only" / "placeholder"
    // DM-specific
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    // Channel-specific
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    // Server-specific (multi-channel)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<ArchiveChannelInfo>,
    /// All unique sender peer_ids in the conversation.
    pub participants: Vec<String>,
    /// Channel archives: the oldest row the exporting device vouched from when it knew it
    /// lacked the channel's start (`channel_held_from`); server archives state it per
    /// channel. Only where history began, never a gap; signed with the manifest. Absent =
    /// no known gap at the start, never proof the channel was held whole (a 0.14 archive
    /// states nothing either).
    #[serde(default, deserialize_with = "lenient_history_from", skip_serializing_if = "Option::is_none")]
    pub history_from: Option<i64>,
    /// Why it began later: "cleared", "joined_later" (and "window" or "retention" from T4).
    #[serde(default, deserialize_with = "lenient_history_reason", skip_serializing_if = "Option::is_none")]
    pub history_reason: Option<String>,
    /// Channel archives: on `history_checked_at` (its ask's send time) the exporting device
    /// compared every row and change of the channel dated from `history_checked_from` on
    /// with one other member's copy and nothing differed. One member's word, never proof
    /// the channel is whole; signed with the manifest.
    #[serde(default, deserialize_with = "lenient_check", skip_serializing_if = "Option::is_none")]
    pub history_checked_from: Option<i64>,
    #[serde(default, deserialize_with = "lenient_check", skip_serializing_if = "Option::is_none")]
    pub history_checked_at: Option<i64>,
}

/// A single message (`messages/{message_id}.json`).
#[derive(Serialize, Deserialize)]
pub(crate) struct ArchiveMessage {
    pub message_id: String,
    pub sender_id: String,
    pub text: String,
    pub timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_mid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// Channel ID — populated only in server (multi-channel) archives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// Microsecond send stamp (0.8.3, v2 signatures) — the v2 payload binds
    /// it, so the viewer needs it to verify. Absent in pre-0.8.3 archives
    /// (their rows are v1-signed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_us: Option<i64>,
    /// Hex link-preview digest (0.8.3, v2 signatures) — same rationale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lp_digest: Option<String>,
    /// Album grouping id, bound by the v3 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<ArchiveReaction>,
    /// Signed blob commitment (hollow-msg4); a commitment, never a blob id or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_pin: Option<String>,
    /// Signed extension map (hollow-msg4).
    #[serde(default, rename = "msg_ext", skip_serializing_if = "Option::is_none")]
    pub ext: Option<crate::node::signed_ext::SignedExt>,
}

/// A reaction attached to a message (inline in `ArchiveMessage`).
#[derive(Serialize, Deserialize)]
pub(crate) struct ArchiveReaction {
    pub emoji: String,
    pub peer_id: String,
    pub added_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

/// An edit history entry (`edits/{message_id}.json` — array per message).
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ArchiveEdit {
    pub message_id: String,
    pub old_text: String,
    pub new_text: String,
    pub edited_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_public_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_timestamp: Option<i64>,
}

/// Deletion evidence (`deletions/{message_id}.json`).
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ArchiveDeletion {
    pub message_id: String,
    pub deleted_text: String,
    pub deleted_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

/// Reaction removal evidence (`reaction_removals/{message_id}.json` — array per message).
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ArchiveReactionRemoval {
    pub message_id: String,
    pub emoji: String,
    pub peer_id: String,
    pub removed_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

/// File metadata (`files/{file_id}.meta.json`).
#[derive(Serialize, Deserialize)]
pub(crate) struct ArchiveFileMetadata {
    pub file_id: String,
    pub file_name: String,
    pub file_ext: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub is_image: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// SHA-256 hex of the file bytes (only present when file is included).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Whether actual file bytes are included in this archive.
    pub included: bool,
}

/// Public key entry (`pubkeys.json` — array).
#[derive(Serialize, Deserialize)]
pub(crate) struct ArchivePubKey {
    pub peer_id: String,
    pub public_key_b64: String,
}

/// Archive-level signature (`archive_signature.json`).
#[derive(Serialize, Deserialize)]
pub(crate) struct ArchiveSignature {
    pub exporter_peer_id: String,
    pub signature_b64: String,
    pub public_key_b64: String,
    /// SHA-256 hex of the canonical archive content.
    pub content_hash_hex: String,
}

// ── Loader result types ─────────────────────────────────────────

/// Per-message verification result.
pub(crate) struct MessageVerification {
    pub message_id: String,
    pub has_signature: bool,
    pub signature_valid: bool,
}

/// Full result of loading an archive.
pub(crate) struct LoadedArchive {
    pub manifest: ArchiveManifest,
    pub messages: Vec<ArchiveMessage>,
    pub edits: Vec<ArchiveEdit>,
    pub deletions: Vec<ArchiveDeletion>,
    pub reaction_removals: Vec<ArchiveReactionRemoval>,
    pub pubkeys: Vec<ArchivePubKey>,
    pub file_metadata: Vec<ArchiveFileMetadata>,
    /// This load's folder of sealed attachment copies under the data root's temp (if any).
    pub files_dir: Option<String>,
    pub archive_signature_valid: bool,
    pub per_message_results: Vec<MessageVerification>,
}

/// Quick-verify summary result.
pub(crate) struct VerifyResult {
    pub archive_type: String,
    pub exporter_peer_id: String,
    pub export_timestamp: i64,
    pub message_count: u32,
    pub archive_signature_valid: bool,
    pub messages_with_valid_sig: u32,
    pub messages_with_invalid_sig: u32,
    pub messages_without_sig: u32,
    pub participant_ids: Vec<String>,
    // DM
    pub peer_id: Option<String>,
    // Channel
    pub server_id: Option<String>,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    // Server (multi-channel)
    pub server_name: Option<String>,
    pub channels: Vec<ArchiveChannelInfo>,
    pub history_from: Option<i64>,
    pub history_reason: Option<String>,
    pub history_checked_from: Option<i64>,
    pub history_checked_at: Option<i64>,
}
