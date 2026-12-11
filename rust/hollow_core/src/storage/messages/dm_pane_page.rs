//! Scroll-up paging of a DM pane (0.15.1): the rows just older than the one the pane
//! shows at its top, read from this device only. The DM twin of the channel pane's
//! `load_channel_messages_page`; nothing here reaches the network.

use rusqlite::{params, OptionalExtension};

use super::{collect_rows, dm_message_from_row, MessageStore, StoredMessage, DM_MSG_COLS};

impl MessageStore {
    /// The `limit` visible rows of `peer_id`'s conversation just older than the cursor
    /// row, oldest first, in [`Self::load_for_peer`]'s order and under its filter. The
    /// cursor is the row named by `before_mid` in this conversation (hidden or not);
    /// without one, or once it is gone, the page starts AT `before_ts` inclusive, so a
    /// row sharing that millisecond comes again (the caller dedups by message id)
    /// rather than never.
    pub fn load_dm_messages_before(&self, peer_id: &str, before_ts: i64, before_mid: Option<&str>, limit: i32) -> Result<Vec<StoredMessage>, String> {
        let cursor: Option<(i64, i64, String, i64)> = match before_mid {
            Some(mid) => self
                .conn
                .query_row(
                    "SELECT timestamp, COALESCE(order_us, timestamp * 1000), COALESCE(message_id, ''), id
                     FROM messages WHERE message_id = ?1 AND peer_id = ?2",
                    params![mid, peer_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|e| format!("Failed to read the DM page cursor: {e}"))?,
            None => None,
        };
        // The row value walks the rows sharing the cursor's millisecond; the plain range
        // keeps the read on (peer_id, timestamp).
        let tie = if cursor.is_some() {
            "AND (timestamp != ?2 OR (COALESCE(order_us, timestamp * 1000), COALESCE(message_id, ''), id) < (?4, ?5, ?6))"
        } else {
            ""
        };
        let sql = format!(
            "SELECT {DM_MSG_COLS}
             FROM messages
             WHERE peer_id = ?1 AND hidden_at IS NULL AND timestamp <= ?2 {tie}
             ORDER BY timestamp DESC, COALESCE(order_us, timestamp * 1000) DESC, message_id DESC, id DESC
             LIMIT ?3"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| format!("Failed to prepare the DM page query: {e}"))?;
        let limit = limit.clamp(1, 500);
        let ts = cursor.as_ref().map_or(before_ts, |c| c.0);
        let rows = match &cursor {
            Some((_, ord, mid, id)) => stmt.query_map(params![peer_id, ts, limit, ord, mid, id], dm_message_from_row),
            None => stmt.query_map(params![peer_id, ts, limit], dm_message_from_row),
        }
        .map_err(|e| format!("Failed to query the DM page: {e}"))?;
        let mut out = collect_rows(rows, "DM page")?;
        out.reverse();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::RowV4;
    use super::*;

    fn store() -> MessageStore {
        MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
    }

    fn put(s: &MessageStore, peer: &str, mid: &str, ts: i64, ous: Option<i64>) {
        s.insert(peer, mid, false, ts, None, None, Some(mid), None, None, ous, None, RowV4::NONE).unwrap();
    }

    fn texts(rows: &[StoredMessage]) -> Vec<String> {
        rows.iter().map(|m| m.text.clone()).collect()
    }

    /// Paging down the whole conversation from its newest page yields every visible row
    /// once, in the pane's order, including rows sharing a millisecond across a page edge.
    #[test]
    fn dm_pages_walk_every_row_once_in_pane_order() {
        let s = store();
        for i in 0..23i64 {
            // Three rows a millisecond, so page edges fall inside a millisecond.
            put(&s, "peer", &format!("m{i:02}"), 1_000 + i / 3, None);
        }
        put(&s, "other", "x1", 1_003, None);
        let whole = texts(&s.load_for_peer("peer", 500).unwrap());
        assert_eq!(whole.len(), 23);
        let mut got: Vec<String> = Vec::new();
        let mut page = s.load_for_peer("peer", 5).unwrap();
        while !page.is_empty() {
            let (ts, mid) = (page[0].timestamp, page[0].message_id.clone());
            let mut t = texts(&page);
            t.extend(got);
            got = t;
            page = s.load_dm_messages_before("peer", ts, mid.as_deref(), 5).unwrap();
        }
        assert_eq!(got, whole, "paged rows differ from one read of the conversation");
    }

    /// A page names only rows strictly older than the cursor in the pane's order (the
    /// sender stamp breaks a millisecond's tie), never a hidden row or another
    /// conversation's.
    #[test]
    fn dm_page_is_strictly_below_its_cursor_and_visible_only() {
        let s = store();
        put(&s, "peer", "a", 10, Some(10_005));
        put(&s, "peer", "b", 10, Some(10_001));
        put(&s, "peer", "c", 9, None);
        put(&s, "peer", "h", 8, None);
        put(&s, "other", "o", 7, None);
        s.conn.execute("UPDATE messages SET hidden_at = 1 WHERE message_id = 'h'", []).unwrap();
        let rows = s.load_dm_messages_before("peer", 10, Some("a"), 10).unwrap();
        assert_eq!(texts(&rows), vec!["c", "b"]);
        let rows = s.load_dm_messages_before("peer", 10, Some("b"), 10).unwrap();
        assert_eq!(texts(&rows), vec!["c"]);
        // A cursor id from another conversation is no cursor: the page starts at the ms.
        let rows = s.load_dm_messages_before("peer", 9, Some("o"), 10).unwrap();
        assert_eq!(texts(&rows), vec!["c"]);
    }
}
