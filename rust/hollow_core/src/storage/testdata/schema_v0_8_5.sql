CREATE TABLE messages (
                id        INTEGER PRIMARY KEY AUTOINCREMENT,
                peer_id   TEXT    NOT NULL,
                text      TEXT    NOT NULL,
                is_mine   INTEGER NOT NULL,
                timestamp INTEGER NOT NULL
            , signature TEXT, public_key TEXT, message_id TEXT, edited_at INTEGER, hidden_at INTEGER, reply_to_mid TEXT, file_id TEXT, link_preview_json TEXT, order_us INTEGER, updated_at INTEGER);
CREATE TABLE olm_account (
                id     INTEGER PRIMARY KEY CHECK (id = 1),
                pickle TEXT NOT NULL
            );
CREATE TABLE olm_sessions (
                peer_id TEXT PRIMARY KEY,
                pickle  TEXT NOT NULL
            );
CREATE TABLE channel_messages (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                sender_id  TEXT    NOT NULL,
                text       TEXT    NOT NULL,
                is_mine    INTEGER NOT NULL,
                timestamp  INTEGER NOT NULL, signature TEXT, public_key TEXT, message_id TEXT, edited_at INTEGER, hidden_at INTEGER, reply_to_mid TEXT, file_id TEXT, link_preview_json TEXT, order_us INTEGER, updated_at INTEGER,
                UNIQUE(server_id, channel_id, sender_id, timestamp, text)
            );
CREATE TABLE servers (
                server_id  TEXT PRIMARY KEY,
                state_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
CREATE TABLE crdt_ops (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                server_id   TEXT NOT NULL,
                hlc_ms      INTEGER NOT NULL,
                hlc_counter INTEGER NOT NULL,
                author      TEXT NOT NULL,
                op_json     TEXT NOT NULL,
                UNIQUE(server_id, hlc_ms, hlc_counter, author)
            );
CREATE TABLE hlc_state (
                id          INTEGER PRIMARY KEY CHECK (id = 1),
                physical_ms INTEGER NOT NULL,
                counter     INTEGER NOT NULL,
                actor       TEXT NOT NULL
            );
CREATE TABLE user_profiles (
                peer_id      TEXT PRIMARY KEY,
                display_name TEXT NOT NULL DEFAULT '',
                status       TEXT NOT NULL DEFAULT '',
                about_me     TEXT NOT NULL DEFAULT '',
                updated_at   INTEGER NOT NULL DEFAULT 0
            , avatar BLOB, banner BLOB, twitch_username TEXT NOT NULL DEFAULT '', showcase_board TEXT NOT NULL DEFAULT '', showcase_assets BLOB, profile_sig TEXT, profile_pk TEXT, profile_avatar_hash TEXT);
CREATE TABLE message_edits (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id  TEXT    NOT NULL,
                old_text    TEXT    NOT NULL,
                new_text    TEXT    NOT NULL,
                edited_at   INTEGER NOT NULL,
                signature   TEXT,
                public_key  TEXT
            , prev_signature TEXT, prev_public_key TEXT, prev_timestamp INTEGER);
CREATE TABLE message_deletions (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id  TEXT    NOT NULL,
                deleted_text TEXT   NOT NULL,
                deleted_at  INTEGER NOT NULL,
                signature   TEXT,
                public_key  TEXT
            );
CREATE TABLE message_reactions (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id TEXT    NOT NULL,
                emoji      TEXT    NOT NULL,
                peer_id    TEXT    NOT NULL,
                added_at   INTEGER NOT NULL,
                signature  TEXT,
                public_key TEXT,
                UNIQUE(message_id, emoji, peer_id)
            );
CREATE TABLE reaction_removals (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id TEXT    NOT NULL,
                emoji      TEXT    NOT NULL,
                peer_id    TEXT    NOT NULL,
                removed_at INTEGER NOT NULL,
                signature  TEXT,
                public_key TEXT
            );
CREATE TABLE friends (
                peer_id      TEXT PRIMARY KEY,
                status       TEXT NOT NULL,
                direction    TEXT NOT NULL DEFAULT '',
                requested_at INTEGER NOT NULL DEFAULT 0,
                updated_at   INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE app_settings (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
CREATE TABLE blocked_peers (
                peer_id    TEXT PRIMARY KEY,
                blocked_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE emote_blobs (
                hash     TEXT PRIMARY KEY,
                bytes    BLOB NOT NULL,
                animated INTEGER NOT NULL DEFAULT 0,
                added_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE personal_emotes (
                name     TEXT PRIMARY KEY,
                hash     TEXT NOT NULL,
                animated INTEGER NOT NULL DEFAULT 0,
                source   TEXT NOT NULL DEFAULT '',
                added_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE mls_identity (
                id              INTEGER PRIMARY KEY CHECK (id = 1),
                signer_data     BLOB NOT NULL,
                credential_data BLOB NOT NULL,
                storage_data    BLOB
            );
CREATE TABLE files (
                file_id         TEXT PRIMARY KEY,
                file_name       TEXT NOT NULL,
                file_ext        TEXT NOT NULL,
                mime_type       TEXT NOT NULL,
                size_bytes      INTEGER NOT NULL,
                chunk_count     INTEGER NOT NULL,
                chunks_received INTEGER NOT NULL DEFAULT 0,
                is_image        INTEGER NOT NULL DEFAULT 0,
                width           INTEGER,
                height          INTEGER,
                message_id      TEXT,
                context_type    TEXT NOT NULL,
                context_id      TEXT NOT NULL,
                sender_id       TEXT NOT NULL,
                is_mine         INTEGER NOT NULL DEFAULT 0,
                created_at      INTEGER NOT NULL,
                completed_at    INTEGER,
                disk_path       TEXT,
                hidden_at       INTEGER
            , video_thumb_json TEXT, expired_at INTEGER, content_id TEXT);
CREATE TABLE file_chunks (
                file_id     TEXT    NOT NULL,
                chunk_index INTEGER NOT NULL,
                received_at INTEGER NOT NULL,
                PRIMARY KEY (file_id, chunk_index)
            );
CREATE TABLE verified_peers (
                peer_id     TEXT PRIMARY KEY,
                verified_at INTEGER NOT NULL
            );
CREATE TABLE security_alerts (
                alert_id        TEXT PRIMARY KEY,
                peer_id         TEXT NOT NULL,
                kind            TEXT NOT NULL,
                detail          TEXT NOT NULL DEFAULT '',
                created_at      INTEGER NOT NULL,
                acknowledged_at INTEGER
            );
CREATE TABLE olm_key_pins (
                device_peer_id TEXT PRIMARY KEY,
                identity_key   TEXT NOT NULL,
                pinned_at      INTEGER NOT NULL
            );
CREATE TABLE shares (
                root_hash       TEXT PRIMARY KEY,
                file_name       TEXT NOT NULL,
                file_ext        TEXT NOT NULL,
                mime            TEXT NOT NULL,
                total_size      INTEGER NOT NULL,
                chunk_size      INTEGER NOT NULL,
                chunk_count     INTEGER NOT NULL,
                manifest_json   TEXT NOT NULL,
                encryption_key  BLOB NOT NULL,
                share_link      TEXT NOT NULL,
                state           TEXT NOT NULL,
                seeding         INTEGER NOT NULL DEFAULT 1,
                disk_path       TEXT,
                save_dir        TEXT,
                bytes_uploaded  INTEGER NOT NULL DEFAULT 0,
                created_at      INTEGER NOT NULL,
                completed_at    INTEGER
            , server_id TEXT, context_type TEXT);
CREATE TABLE server_blobs (
                server_id TEXT NOT NULL,
                key       TEXT NOT NULL,
                value     TEXT NOT NULL,
                PRIMARY KEY (server_id, key)
            );
CREATE TABLE share_chunks (
                root_hash    TEXT PRIMARY KEY,
                bitmap_blob  BLOB NOT NULL,
                updated_at   INTEGER NOT NULL
            );
CREATE TABLE conferences (
                conf_id          TEXT PRIMARY KEY,
                name             TEXT NOT NULL,
                waiting_room     INTEGER NOT NULL DEFAULT 1,
                access_code_hash TEXT,
                co_hosts         TEXT NOT NULL DEFAULT '[]',
                broadcast_mode   INTEGER NOT NULL DEFAULT 0,
                created_at       INTEGER NOT NULL
            );
CREATE VIRTUAL TABLE messages_fts USING fts5(
                text, content='messages', content_rowid='id'
            );
CREATE VIRTUAL TABLE channel_messages_fts USING fts5(
                text, content='channel_messages', content_rowid='id'
            );
CREATE TABLE device_lists (
                master_peer_id TEXT PRIMARY KEY,
                json           TEXT    NOT NULL,
                version        INTEGER NOT NULL DEFAULT 0,
                updated_at     INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE device_links (
                device_peer_id TEXT PRIMARY KEY,
                master_peer_id TEXT NOT NULL
            );
CREATE TABLE device_labels (
                device_peer_id TEXT PRIMARY KEY,
                label          TEXT NOT NULL DEFAULT ''
            );
CREATE INDEX idx_messages_peer_ts ON messages (peer_id, timestamp);
CREATE INDEX idx_channel_msgs ON channel_messages (server_id, channel_id, timestamp);
CREATE INDEX idx_crdt_ops_server ON crdt_ops (server_id, hlc_ms);
CREATE INDEX idx_messages_msg_id ON messages (message_id);
CREATE INDEX idx_channel_msgs_msg_id ON channel_messages (message_id);
CREATE INDEX idx_edits_msg_id ON message_edits (message_id);
CREATE INDEX idx_deletions_msg_id ON message_deletions (message_id);
CREATE INDEX idx_reactions_msg_id ON message_reactions (message_id);
CREATE INDEX idx_files_message ON files (message_id);
CREATE INDEX idx_files_context ON files (context_type, context_id);
CREATE INDEX idx_messages_peer_updated ON messages (peer_id, updated_at);
CREATE INDEX idx_channel_msgs_updated ON channel_messages (server_id, channel_id, updated_at);
CREATE INDEX idx_security_alerts_peer
                ON security_alerts (peer_id, acknowledged_at);
CREATE INDEX idx_shares_state ON shares(state);
CREATE INDEX idx_shares_seeding ON shares(seeding);
CREATE INDEX idx_device_links_master ON device_links (master_peer_id);
CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid, text) VALUES (new.id, new.text);
            END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
            END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
                INSERT INTO messages_fts(messages_fts, rowid, text) VALUES('delete', old.id, old.text);
                INSERT INTO messages_fts(rowid, text) VALUES (new.id, new.text);
            END;
CREATE TRIGGER channel_messages_fts_ai AFTER INSERT ON channel_messages BEGIN
                INSERT INTO channel_messages_fts(rowid, text) VALUES (new.id, new.text);
            END;
CREATE TRIGGER channel_messages_fts_ad AFTER DELETE ON channel_messages BEGIN
                INSERT INTO channel_messages_fts(channel_messages_fts, rowid, text) VALUES('delete', old.id, old.text);
            END;
CREATE TRIGGER channel_messages_fts_au AFTER UPDATE ON channel_messages BEGIN
                INSERT INTO channel_messages_fts(channel_messages_fts, rowid, text) VALUES('delete', old.id, old.text);
                INSERT INTO channel_messages_fts(rowid, text) VALUES (new.id, new.text);
            END;
INSERT INTO app_settings (key, value) VALUES ('fts_backfilled', '1');
