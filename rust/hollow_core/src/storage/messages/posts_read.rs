//! Which channel posts' ciphertexts this phone read: the app live, or an earlier push
//! fetch. The relay may still hold a post's offline copy then, and a wake that finds only
//! that copy has nothing new. The used-up MLS key alone cannot say so: a damaged or forged
//! frame uses a key up too, before its content is checked.

use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

use super::{ddl, MessageStore};

/// Far more than the copies a relay holds for one phone at once.
const REMEMBERED: i64 = 1024;

pub(super) fn create(conn: &Connection) -> Result<(), String> {
    ddl(conn, "channel_posts_read table",
        "CREATE TABLE IF NOT EXISTS channel_posts_read (
            seq    INTEGER PRIMARY KEY AUTOINCREMENT,
            digest BLOB NOT NULL UNIQUE
        )")
}

/// What a post's ciphertext is remembered by.
pub(crate) fn digest(ciphertext: &[u8]) -> Vec<u8> {
    Sha256::digest(ciphertext).to_vec()
}

impl MessageStore {
    /// Remember that the post this exact ciphertext carries is stored here.
    pub(crate) fn note_channel_post_read(&self, ciphertext: &[u8]) -> Result<(), String> {
        self.note_channel_post_digest(&digest(ciphertext))
    }

    /// [`Self::note_channel_post_read`] by the ciphertext's [`digest`].
    pub(crate) fn note_channel_post_digest(&self, digest: &[u8]) -> Result<(), String> {
        let err = |e: rusqlite::Error| format!("channel_posts_read: {e}");
        self.conn
            .execute("INSERT OR IGNORE INTO channel_posts_read (digest) VALUES (?1)", params![digest])
            .map_err(err)?;
        self.conn
            .execute(
                "DELETE FROM channel_posts_read WHERE seq <= (SELECT MAX(seq) FROM channel_posts_read) - ?1",
                params![REMEMBERED],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// False when it cannot be told: the frame then counts as unread.
    pub(crate) fn channel_post_was_read(&self, ciphertext: &[u8]) -> bool {
        self.conn
            .query_row("SELECT 1 FROM channel_posts_read WHERE digest = ?1", params![digest(ciphertext)], |_| Ok(()))
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_ciphertext_counts_as_read_and_the_oldest_go_first() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = MessageStore::open(&tmp.path().join("read.db").to_string_lossy(), &"ab".repeat(32)).unwrap();
        store.note_channel_post_read(b"first").unwrap();
        store.note_channel_post_read(b"first").unwrap();
        assert!(store.channel_post_was_read(b"first"));
        assert!(!store.channel_post_was_read(b"firsT"));
        for n in 0..REMEMBERED {
            store.note_channel_post_read(&n.to_be_bytes()).unwrap();
        }
        assert!(!store.channel_post_was_read(b"first"), "the list grows without end");
        assert!(store.channel_post_was_read(&(REMEMBERED - 1).to_be_bytes()) && store.channel_post_was_read(&1i64.to_be_bytes()));
    }

    /// Another device reads with its own MLS state: a copy of this database names nothing
    /// as read for it, nor does this one for the device a phrase restore makes.
    #[test]
    fn no_copy_of_the_database_names_a_post_as_read() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = MessageStore::open(&tmp.path().join("read.db").to_string_lossy(), &"ab".repeat(32)).unwrap();
        for (what, drop_it) in [("a backup", MessageStore::scrub_device_secrets as fn(&MessageStore) -> _), ("a phrase restore", MessageStore::forget_device_secrets)] {
            store.note_channel_post_read(b"post").unwrap();
            drop_it(&store).unwrap();
            assert!(!store.channel_post_was_read(b"post"), "{what} keeps what the old device read");
        }
    }
}
