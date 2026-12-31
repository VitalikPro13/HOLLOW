CREATE TABLE messages (
                id        INTEGER PRIMARY KEY AUTOINCREMENT,
                peer_id   TEXT    NOT NULL,
                text      TEXT    NOT NULL,
                is_mine   INTEGER NOT NULL,
                timestamp INTEGER NOT NULL
            , signature TEXT, public_key TEXT, message_id TEXT, edited_at INTEGER, hidden_at INTEGER, reply_to_mid TEXT, file_id TEXT, link_preview_json TEXT, lp_at INTEGER, order_us INTEGER, album_id TEXT, blob_pin TEXT, signed_ext TEXT, updated_at INTEGER);
CREATE TABLE olm_account (
                id     INTEGER PRIMARY KEY CHECK (id = 1),
                pickle TEXT NOT NULL
            );
CREATE TABLE olm_sessions (
                peer_id TEXT PRIMARY KEY,
                pickle  TEXT NOT NULL,
                sends   INTEGER NOT NULL DEFAULT 0,
                reads   INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE olm_session_floors (
                peer_id TEXT PRIMARY KEY,
                sends   INTEGER NOT NULL,
                reads   INTEGER NOT NULL
            );
CREATE TABLE olm_read_marks (
                peer_id   TEXT PRIMARY KEY,
                sealed_ms INTEGER NOT NULL
            );
CREATE TABLE live_frame_nonces (
                sender     TEXT    NOT NULL,
                nonce      BLOB    NOT NULL,
                expires_ms INTEGER NOT NULL,
                share      TEXT    NOT NULL DEFAULT '',
                placed     INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (sender, nonce)
            );
CREATE TABLE channel_messages (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                sender_id  TEXT    NOT NULL,
                text       TEXT    NOT NULL,
                is_mine    INTEGER NOT NULL,
                timestamp  INTEGER NOT NULL
            , signature TEXT, public_key TEXT, message_id TEXT, edited_at INTEGER, hidden_at INTEGER, reply_to_mid TEXT, file_id TEXT, link_preview_json TEXT, lp_at INTEGER, order_us INTEGER, album_id TEXT, blob_pin TEXT, signed_ext TEXT, dev_device TEXT, dev_sig TEXT, lp_dev TEXT, updated_at INTEGER);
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
                op_json     TEXT NOT NULL, parked_until INTEGER, seen_ms INTEGER NOT NULL DEFAULT 0, content_h TEXT NOT NULL DEFAULT '',
                UNIQUE(server_id, hlc_ms, hlc_counter, author)
            );
CREATE TABLE own_kept (
                server_id   TEXT NOT NULL,
                author      TEXT NOT NULL,
                hlc_ms      INTEGER NOT NULL,
                hlc_counter INTEGER NOT NULL,
                since_ms    INTEGER NOT NULL,
                PRIMARY KEY (server_id, author, hlc_ms, hlc_counter)
            );
CREATE TABLE floor_pending (
                server_id TEXT PRIMARY KEY,
                row_json  TEXT NOT NULL
            );
CREATE TABLE cp_seen (
                server_id     TEXT NOT NULL,
                content_id    TEXT NOT NULL,
                first_fold_ms INTEGER NOT NULL,
                PRIMARY KEY (server_id, content_id)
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
            , avatar BLOB, banner BLOB, twitch_username TEXT NOT NULL DEFAULT '', showcase_board TEXT NOT NULL DEFAULT '', showcase_assets BLOB, profile_sig TEXT, profile_pk TEXT, profile_avatar_hash TEXT, profile_banner_hash TEXT, profile_assets_hash TEXT, avatar_frame TEXT NOT NULL DEFAULT '', avatar_anim TEXT NOT NULL DEFAULT '', banner_anim TEXT NOT NULL DEFAULT '', support_creds TEXT NOT NULL DEFAULT '', support_creds_signed INTEGER NOT NULL DEFAULT 0, stream_overlay TEXT NOT NULL DEFAULT '', stream_overlay_at INTEGER NOT NULL DEFAULT 0, name_color TEXT NOT NULL DEFAULT '', name_color_sig TEXT, name_color_signed TEXT, name_color_for TEXT);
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
            , dev TEXT);
CREATE TABLE message_reactions (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id TEXT    NOT NULL,
                emoji      TEXT    NOT NULL,
                peer_id    TEXT    NOT NULL,
                added_at   INTEGER NOT NULL,
                signature  TEXT,
                public_key TEXT, dev TEXT,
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
            , dev TEXT);
CREATE TABLE friends (
                peer_id      TEXT PRIMARY KEY,
                status       TEXT NOT NULL,
                direction    TEXT NOT NULL DEFAULT '',
                requested_at INTEGER NOT NULL DEFAULT 0,
                updated_at   INTEGER NOT NULL DEFAULT 0
            , card_thumb BLOB);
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
            , kind TEXT NOT NULL DEFAULT 'emote');
CREATE TABLE personal_emotes (
                name     TEXT PRIMARY KEY,
                hash     TEXT NOT NULL,
                animated INTEGER NOT NULL DEFAULT 0,
                source   TEXT NOT NULL DEFAULT '',
                added_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE personal_stickers (
                pack     TEXT NOT NULL DEFAULT '',
                hash     TEXT NOT NULL,
                name     TEXT NOT NULL DEFAULT '',
                animated INTEGER NOT NULL DEFAULT 0,
                w        INTEGER NOT NULL DEFAULT 0,
                h        INTEGER NOT NULL DEFAULT 0,
                source   TEXT NOT NULL DEFAULT '',
                added_at INTEGER NOT NULL DEFAULT 0, position INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (pack, hash)
            );
CREATE TABLE personal_gifs (
                hash     TEXT PRIMARY KEY,
                name     TEXT NOT NULL DEFAULT '',
                w        INTEGER NOT NULL DEFAULT 0,
                h        INTEGER NOT NULL DEFAULT 0,
                source   TEXT NOT NULL DEFAULT '',
                added_at INTEGER NOT NULL DEFAULT 0,
                position INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE mls_identity (
                id              INTEGER PRIMARY KEY CHECK (id = 1),
                signer_data     BLOB NOT NULL,
                credential_data BLOB NOT NULL,
                storage_data    BLOB
            );
CREATE TABLE mls_storage (
                scope TEXT NOT NULL,
                k     BLOB NOT NULL,
                v     BLOB NOT NULL,
                PRIMARY KEY (scope, k)
            ) WITHOUT ROWID;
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
            , video_thumb_json TEXT, kept_video TEXT, expired_at INTEGER, share_ref_json TEXT, thumb_b64 TEXT, sha256 TEXT, meta_dev TEXT, node_pinned INTEGER, held_blob_ref TEXT, held_blob_from TEXT, content_id TEXT);
CREATE TABLE file_chunks (
                file_id     TEXT    NOT NULL,
                chunk_index INTEGER NOT NULL,
                received_at INTEGER NOT NULL,
                PRIMARY KEY (file_id, chunk_index)
            );
CREATE TABLE channel_floors (
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                floor_ts   INTEGER NOT NULL, exact_from INTEGER, history_from INTEGER,
                PRIMARY KEY (server_id, channel_id)
            );
CREATE TABLE channel_cleared_ids (
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                mid_hash   INTEGER NOT NULL,
                ts         INTEGER NOT NULL,
                PRIMARY KEY (server_id, channel_id, mid_hash)
            ) WITHOUT ROWID;
CREATE TABLE channel_sync_holes (
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                below      INTEGER NOT NULL,
                all_from   INTEGER, below_mid TEXT, live_from INTEGER, claimed_by TEXT, claimed_at INTEGER, returned INTEGER,
                PRIMARY KEY (server_id, channel_id)
            );
CREATE TABLE channel_history_known (
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                source     TEXT    NOT NULL,
                witnesses  TEXT    NOT NULL,
                top_ts     INTEGER NOT NULL,
                top_mid    TEXT,
                at_ms      INTEGER NOT NULL, device TEXT,
                PRIMARY KEY (server_id, channel_id, source)
            ) WITHOUT ROWID;
CREATE TABLE channel_window_marks (
            server_id  TEXT    NOT NULL,
            channel_id TEXT    NOT NULL,
            kept_from  INTEGER NOT NULL,
            PRIMARY KEY (server_id, channel_id)
        ) WITHOUT ROWID;
CREATE TABLE server_retention_seen (
            server_id TEXT    PRIMARY KEY,
            seen_ms   INTEGER NOT NULL,
            seen_row  INTEGER NOT NULL
        ) WITHOUT ROWID;
CREATE TABLE server_retention (
            server_id TEXT    PRIMARY KEY,
            since_ms  INTEGER NOT NULL,
            days      INTEGER NOT NULL
        ) WITHOUT ROWID;
CREATE TABLE channel_cleared_senders (
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                sender_id  TEXT    NOT NULL,
                last_ts    INTEGER NOT NULL,
                PRIMARY KEY (server_id, channel_id, sender_id)
            ) WITHOUT ROWID;
CREATE TABLE channel_cleared_tail (
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                ts         INTEGER NOT NULL,
                h          INTEGER NOT NULL,
                PRIMARY KEY (server_id, channel_id, ts, h)
            ) WITHOUT ROWID;
CREATE TABLE channel_cleared_days (
                server_id  TEXT    NOT NULL,
                channel_id TEXT    NOT NULL,
                day        INTEGER NOT NULL,
                n          INTEGER NOT NULL,
                h          INTEGER NOT NULL,
                PRIMARY KEY (server_id, channel_id, day)
            ) WITHOUT ROWID;
CREATE TABLE channel_cleared_devices (
                server_id TEXT    NOT NULL,
                sender_id TEXT    NOT NULL,
                device    TEXT    NOT NULL,
                reactor   INTEGER NOT NULL,
                last_ts   INTEGER NOT NULL,
                PRIMARY KEY (server_id, sender_id, device, reactor)
            ) WITHOUT ROWID;
CREATE TABLE channel_cleared_files (
                file_id  TEXT NOT NULL,
                file_ext TEXT NOT NULL,
                PRIMARY KEY (file_id, file_ext)
            ) WITHOUT ROWID;
CREATE TABLE overlay_people (
                master      TEXT PRIMARY KEY,
                slot        INTEGER NOT NULL,
                added_at    INTEGER NOT NULL,
                local_look  TEXT,
                their_look  TEXT,
                held_stamp  INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE overlay_blobs (
                hash     TEXT PRIMARY KEY,
                bytes    BLOB NOT NULL,
                animated INTEGER NOT NULL DEFAULT 0,
                added_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE image_verdicts (
                hash       TEXT PRIMARY KEY,
                ok         INTEGER NOT NULL,
                rule       INTEGER NOT NULL,
                checked_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE call_records (
                call_id      TEXT PRIMARY KEY,
                peer_id      TEXT NOT NULL,
                outgoing     INTEGER NOT NULL,
                video        INTEGER NOT NULL DEFAULT 0,
                outcome      TEXT NOT NULL,
                started_at   INTEGER NOT NULL,
                connected_at INTEGER,
                ended_at     INTEGER NOT NULL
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
            , resolved_at INTEGER);
CREATE TABLE olm_key_pins (
                device_peer_id TEXT PRIMARY KEY,
                identity_key   TEXT NOT NULL,
                pinned_at      INTEGER NOT NULL
            );
CREATE TABLE server_blobs (
                server_id TEXT NOT NULL,
                key       TEXT NOT NULL,
                value     TEXT NOT NULL,
                PRIMARY KEY (server_id, key)
            );
CREATE TABLE conferences (
                conf_id          TEXT PRIMARY KEY,
                name             TEXT NOT NULL,
                waiting_room     INTEGER NOT NULL DEFAULT 1,
                access_code_hash TEXT,
                co_hosts         TEXT NOT NULL DEFAULT '[]',
                broadcast_mode   INTEGER NOT NULL DEFAULT 0,
                created_at       INTEGER NOT NULL
            , host_nonce TEXT, link_key TEXT);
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
CREATE TABLE revoked_marks (
                device_peer_id TEXT NOT NULL,
                master_peer_id TEXT NOT NULL,
                PRIMARY KEY (device_peer_id, master_peer_id)
            );
CREATE TABLE roster_pending_seen (
                master_peer_id TEXT NOT NULL,
                base           TEXT NOT NULL,
                device_peer_id TEXT NOT NULL,
                first_seen_ms  INTEGER NOT NULL,
                PRIMARY KEY (master_peer_id, base, device_peer_id)
            );
CREATE TABLE roster_statement_seen (
                master_peer_id TEXT NOT NULL,
                digest         TEXT NOT NULL,
                first_seen_ms  INTEGER NOT NULL,
                dropped_ms     INTEGER,
                PRIMARY KEY (master_peer_id, digest)
            );
CREATE TABLE roster_confirms (
                master_peer_id TEXT NOT NULL,
                device_peer_id TEXT NOT NULL,
                confirmed_ms   INTEGER NOT NULL,
                asked_ms       INTEGER,
                voided_by_ms   INTEGER,
                PRIMARY KEY (master_peer_id, device_peer_id)
            );
CREATE TABLE roster_asks_due (
                subject_master TEXT NOT NULL,
                device_peer_id TEXT NOT NULL,
                due_ms         INTEGER NOT NULL,
                PRIMARY KEY (subject_master, device_peer_id)
            );
CREATE TABLE roster_removal_carried (
                master_peer_id TEXT NOT NULL,
                base           TEXT NOT NULL,
                device_peer_id TEXT NOT NULL,
                first_ms       INTEGER NOT NULL,
                PRIMARY KEY (master_peer_id, base, device_peer_id)
            );
CREATE TABLE roster_carry_device_confirms (
                contact_master TEXT NOT NULL,
                device_peer_id TEXT NOT NULL,
                digest         TEXT NOT NULL,
                at_ms          INTEGER NOT NULL,
                PRIMARY KEY (contact_master, device_peer_id)
            );
CREATE TABLE roster_dirty (
                master_peer_id TEXT PRIMARY KEY,
                at_ms          INTEGER NOT NULL
            );
CREATE TABLE roster_dropped (
                master_peer_id TEXT NOT NULL,
                device_peer_id TEXT NOT NULL,
                PRIMARY KEY (master_peer_id, device_peer_id)
            );
CREATE TABLE server_rosters (
                master_peer_id TEXT NOT NULL,
                r_pub          TEXT NOT NULL,
                json           TEXT NOT NULL,
                bytes          INTEGER NOT NULL,
                last_needed_ms INTEGER NOT NULL,
                PRIMARY KEY (master_peer_id, r_pub)
            );
CREATE TABLE device_labels (
                device_peer_id TEXT PRIMARY KEY,
                label          TEXT NOT NULL DEFAULT ''
            );
CREATE TABLE device_kinds (
                device_peer_id TEXT PRIMARY KEY,
                kind           TEXT NOT NULL
            );
CREATE TABLE pending_server_joins (
                server_id         TEXT PRIMARY KEY,
                requested_at      INTEGER NOT NULL,
                nsfw_confirmed    INTEGER NOT NULL DEFAULT 0,
                twitch_proof_json TEXT,
                state             TEXT NOT NULL DEFAULT 'pending',
                reason            TEXT NOT NULL DEFAULT '',
                last_deposited_at INTEGER NOT NULL DEFAULT 0,
                created_at        INTEGER NOT NULL
            , key_package TEXT, owner_pin TEXT, join_key TEXT, reply_secret TEXT, left_at INTEGER NOT NULL DEFAULT 0, next_ask_at INTEGER NOT NULL DEFAULT 0, wait_step INTEGER NOT NULL DEFAULT 0);
CREATE TABLE owned_art (
                hash        TEXT PRIMARY KEY,
                role        TEXT NOT NULL DEFAULT '',
                item_id     TEXT NOT NULL DEFAULT '',
                title       TEXT NOT NULL DEFAULT '',
                artist_name TEXT NOT NULL DEFAULT '',
                artist_slug TEXT NOT NULL DEFAULT '',
                artist_url  TEXT NOT NULL DEFAULT '',
                license     TEXT NOT NULL DEFAULT '',
                imported_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE redeem_codes (
                code        TEXT PRIMARY KEY,
                received_at INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE support_creds_own (
                item         TEXT PRIMARY KEY,
                entry_json   TEXT NOT NULL DEFAULT '',
                slug         TEXT NOT NULL DEFAULT '',
                title        TEXT NOT NULL DEFAULT '',
                artist_name  TEXT NOT NULL DEFAULT '',
                redeemed_at  INTEGER NOT NULL DEFAULT 0
            );
CREATE TABLE file_keys (
                uid        BLOB PRIMARY KEY,
                key        BLOB NOT NULL,
                nonce      BLOB NOT NULL,
                version    INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL
            );
CREATE TABLE signed_cards (
                master       TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                updated_at   INTEGER NOT NULL,
                avatar_hash  TEXT NOT NULL,
                sig          TEXT NOT NULL,
                pk           TEXT NOT NULL
            );
CREATE TABLE fetch_kept (
            seq       INTEGER PRIMARY KEY AUTOINCREMENT,
            pool      INTEGER NOT NULL,
            scope     TEXT NOT NULL,
            sender    TEXT NOT NULL,
            device    TEXT NOT NULL,
            room      TEXT NOT NULL,
            frame     BLOB NOT NULL,
            frame_sha BLOB NOT NULL UNIQUE,
            body_sha  BLOB,
            opened    BLOB,
            weight    INTEGER NOT NULL,
            kept_ms   INTEGER NOT NULL
        );
CREATE TABLE channel_posts_read (
            seq    INTEGER PRIMARY KEY AUTOINCREMENT,
            digest BLOB NOT NULL UNIQUE
        );
CREATE TABLE channel_change_keys (
            row_id     INTEGER PRIMARY KEY,
            server_id  TEXT NOT NULL,
            channel_id TEXT NOT NULL,
            chg_at     INTEGER,
            chg_h      INTEGER,
            dirty      INTEGER NOT NULL DEFAULT 1,
            gen        INTEGER NOT NULL DEFAULT 0
        );
CREATE TABLE dm_change_keys (
            row_id  INTEGER PRIMARY KEY,
            peer_id TEXT NOT NULL,
            chg_at  INTEGER,
            chg_h   INTEGER,
            dirty   INTEGER NOT NULL DEFAULT 1,
            gen     INTEGER NOT NULL DEFAULT 0
        );
CREATE TABLE mid_sweep_reask (
            kind       TEXT NOT NULL,
            a          TEXT NOT NULL,
            b          TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (kind, a, b)
        );
CREATE TABLE mid_sweep_gone (
            kind       TEXT NOT NULL,
            a          TEXT NOT NULL,
            b          TEXT NOT NULL,
            message_id TEXT NOT NULL,
            PRIMARY KEY (kind, a, b, message_id)
        );
CREATE TABLE dm_sync_holes (
            convo     TEXT PRIMARY KEY,
            below     INTEGER NOT NULL,
            below_mid TEXT NOT NULL DEFAULT '',
            all_from  INTEGER NOT NULL,
            returned  INTEGER NOT NULL DEFAULT 0,
            opened_at INTEGER NOT NULL,
            probe     INTEGER NOT NULL DEFAULT 0
        );
CREATE TABLE dm_history_whole (
            convo TEXT PRIMARY KEY,
            at    INTEGER NOT NULL
        );
CREATE INDEX idx_messages_peer_ts ON messages (peer_id, timestamp);
CREATE INDEX live_frame_nonces_share ON live_frame_nonces (placed, share, expires_ms);
CREATE INDEX idx_channel_msgs ON channel_messages (server_id, channel_id, timestamp);
CREATE INDEX idx_crdt_ops_server ON crdt_ops (server_id, hlc_ms);
CREATE INDEX idx_messages_msg_id ON messages (message_id);
CREATE UNIQUE INDEX idx_channel_msgs_msg_id
     ON channel_messages (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX idx_edits_msg_id ON message_edits (message_id);
CREATE INDEX idx_deletions_msg_id ON message_deletions (message_id);
CREATE INDEX idx_reactions_msg_id ON message_reactions (message_id);
CREATE INDEX idx_reaction_removals_msg_id ON reaction_removals (message_id);
CREATE INDEX idx_files_message ON files (message_id);
CREATE INDEX idx_files_context ON files (context_type, context_id);
CREATE INDEX idx_messages_peer_updated ON messages (peer_id, updated_at);
CREATE INDEX idx_channel_msgs_updated ON channel_messages (server_id, channel_id, updated_at);
CREATE INDEX idx_channel_msgs_sender_ts
     ON channel_messages (server_id, channel_id, sender_id, timestamp);
CREATE INDEX idx_cleared_ids_ts ON channel_cleared_ids (server_id, channel_id, ts);
CREATE INDEX idx_image_verdicts_at ON image_verdicts (checked_at);
CREATE INDEX idx_call_records_peer
             ON call_records (peer_id, started_at);
CREATE INDEX idx_security_alerts_peer
                ON security_alerts (peer_id, acknowledged_at);
CREATE INDEX idx_device_links_master ON device_links (master_peer_id);
CREATE INDEX idx_owned_art_item ON owned_art (item_id);
CREATE INDEX idx_fetch_kept_room ON fetch_kept (room, seq);
CREATE INDEX idx_fetch_kept_scope ON fetch_kept (pool, scope);
CREATE INDEX idx_cck_dirty ON channel_change_keys (server_id, channel_id) WHERE dirty = 1;
CREATE INDEX idx_cck_at ON channel_change_keys (server_id, channel_id, chg_at) WHERE chg_at IS NOT NULL;
CREATE INDEX idx_channel_msgs_file ON channel_messages (file_id) WHERE file_id IS NOT NULL;
CREATE UNIQUE INDEX idx_removals_unique ON reaction_removals (message_id, emoji, peer_id, removed_at);
CREATE INDEX idx_dck_dirty ON dm_change_keys (peer_id) WHERE dirty = 1;
CREATE INDEX idx_dck_at ON dm_change_keys (peer_id, chg_at) WHERE chg_at IS NOT NULL;
CREATE INDEX idx_dm_msgs_file ON messages (file_id) WHERE file_id IS NOT NULL;
CREATE TRIGGER held_ref_dies_on_hide AFTER UPDATE OF hidden_at ON messages
      WHEN new.hidden_at IS NOT NULL BEGIN
        UPDATE files SET held_blob_ref = NULL, held_blob_from = NULL
         WHERE message_id = new.message_id AND context_type = 'dm' AND held_blob_ref IS NOT NULL;
      END;
CREATE TRIGGER held_ref_dies_with_row AFTER DELETE ON messages BEGIN
        UPDATE files SET held_blob_ref = NULL, held_blob_from = NULL
         WHERE message_id = old.message_id AND context_type = 'dm' AND held_blob_ref IS NOT NULL;
      END;
CREATE TRIGGER held_ref_dies_on_expiry AFTER UPDATE OF expired_at ON files
      WHEN new.expired_at IS NOT NULL AND new.held_blob_ref IS NOT NULL BEGIN
        UPDATE files SET held_blob_ref = NULL, held_blob_from = NULL WHERE file_id = new.file_id;
      END;
CREATE TRIGGER cck_react_ai AFTER INSERT ON message_reactions BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE message_id = NEW.message_id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_react_au AFTER UPDATE ON message_reactions BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE message_id = NEW.message_id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_react_ad AFTER DELETE ON message_reactions BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE message_id = OLD.message_id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_unreact_ai AFTER INSERT ON reaction_removals BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE message_id = NEW.message_id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_unreact_ad AFTER DELETE ON reaction_removals BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE message_id = OLD.message_id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_row_au AFTER UPDATE OF text, edited_at, hidden_at, link_preview_json, lp_at, file_id ON channel_messages BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE id = NEW.id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_row_ai AFTER INSERT ON channel_messages WHEN NEW.edited_at IS NOT NULL OR NEW.hidden_at IS NOT NULL
               OR NEW.link_preview_json IS NOT NULL OR NEW.file_id IS NOT NULL
               OR EXISTS (SELECT 1 FROM message_reactions WHERE message_id = NEW.message_id)
               OR EXISTS (SELECT 1 FROM reaction_removals WHERE message_id = NEW.message_id) BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE id = NEW.id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_row_ad AFTER DELETE ON channel_messages BEGIN DELETE FROM channel_change_keys WHERE row_id = OLD.id; END;
CREATE TRIGGER cck_file_ai AFTER INSERT ON files BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE file_id = NEW.file_id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER cck_file_au AFTER UPDATE OF mime_type, is_image, width, height, thumb_b64, message_id ON files BEGIN INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE file_id = NEW.file_id
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1; END;
CREATE TRIGGER dm_cck_react_ai AFTER INSERT ON message_reactions BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (message_id = NEW.message_id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_react_au AFTER UPDATE ON message_reactions BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (message_id = NEW.message_id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_react_ad AFTER DELETE ON message_reactions BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (message_id = OLD.message_id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_unreact_ai AFTER INSERT ON reaction_removals BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (message_id = NEW.message_id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_unreact_ad AFTER DELETE ON reaction_removals BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (message_id = OLD.message_id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_row_au AFTER UPDATE OF text, edited_at, hidden_at, link_preview_json, lp_at, file_id, message_id, peer_id ON messages BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (id = NEW.id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_row_ai AFTER INSERT ON messages WHEN NEW.edited_at IS NOT NULL OR NEW.hidden_at IS NOT NULL
               OR NEW.link_preview_json IS NOT NULL OR NEW.file_id IS NOT NULL
               OR EXISTS (SELECT 1 FROM message_reactions WHERE message_id = NEW.message_id)
               OR EXISTS (SELECT 1 FROM reaction_removals WHERE message_id = NEW.message_id) BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (id = NEW.id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_row_ad AFTER DELETE ON messages BEGIN DELETE FROM dm_change_keys WHERE row_id = OLD.id; END;
CREATE TRIGGER dm_cck_file_ai AFTER INSERT ON files BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (file_id = NEW.file_id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
CREATE TRIGGER dm_cck_file_au AFTER UPDATE OF mime_type, is_image, width, height, thumb_b64, message_id, context_type, context_id ON files BEGIN INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE (file_id = NEW.file_id) AND message_id IS NOT NULL AND message_id <> ''
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id; END;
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
INSERT INTO app_settings (key, value) VALUES ('change_keys_v1', '1');
INSERT INTO app_settings (key, value) VALUES ('dm_change_keys_v1', '1');
INSERT INTO app_settings (key, value) VALUES ('fts_backfilled', '1');
