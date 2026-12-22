//! Who a channel post mentions: one rule for the sender's push flag and hint, a live
//! post, a received hint, a post a woken device fetched, the unread recount and the
//! highlight. A receiver always judges by this itself and never trusts the sender's push
//! flag.

use std::borrow::Borrow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;

use crate::crdt::server_state::ServerState;

/// Every name a server's members go by as held here, lowercased, with who holds it. Built
/// once for any number of posts.
pub(crate) struct MemberNames(BTreeMap<String, Vec<(String, String)>>);

impl MemberNames {
    pub(crate) fn of(server: &ServerState, profile_names: &HashMap<String, String>) -> Self {
        let mut held = Self(BTreeMap::new());
        for member in server.members.keys() {
            held.add(server, member, profile_names);
        }
        held
    }

    fn add(&mut self, server: &ServerState, member: &str, profile_names: &HashMap<String, String>) {
        for name in names_of(server, member, profile_names.get(member).map(String::as_str)) {
            self.0.entry(name.to_lowercase()).or_default().push((member.to_string(), name));
        }
    }
}

/// Every mention in one post, read once however many members are then asked about.
#[derive(Default)]
pub(crate) struct PostMentions {
    pub(crate) everyone: bool,
    /// The names after each `@`, for the hint: a member's whole name as it is held here,
    /// or the bare word where no member's name stands. Empty for an `@everyone` post.
    pub(crate) names: Vec<String>,
    reply_author: Option<String>,
    members: HashSet<String>,
}

impl PostMentions {
    /// `profile_names` (by master) is read only for a post that may name someone. A name
    /// missing from it can only add a mention: the shorter name it would have outranked
    /// then counts.
    pub(crate) fn read(
        server: &ServerState,
        text: &str,
        reply_author: Option<String>,
        profile_names: impl FnOnce() -> HashMap<String, String>,
    ) -> Self {
        Self::read_among(text, reply_author, || MemberNames::of(server, &profile_names()))
    }

    /// [`Self::read`] against names already built. `names` is asked for only when the post
    /// may name someone.
    pub(crate) fn read_among<N: Borrow<MemberNames>>(
        text: &str,
        reply_author: Option<String>,
        names: impl FnOnce() -> N,
    ) -> Self {
        let mut read = Self { everyone: text.contains("@everyone"), reply_author, ..Self::default() };
        if read.everyone || !text.contains('@') {
            return read;
        }
        let names = names();
        let held = &names.borrow().0;
        let mut found: BTreeSet<&str> = BTreeSet::new();
        let lower = text.to_lowercase();
        // Lowercasing can move a byte offset but never adds or drops an '@'.
        for ((at, _), (low, _)) in text.match_indices('@').zip(lower.match_indices('@')) {
            let before = lower[..low].chars().next_back();
            if before.is_some_and(in_word) {
                continue;
            }
            if let Some(name) = longest_whole_name(held, &lower[low + 1..]) {
                found.insert(name);
            } else if before.is_none_or(char::is_whitespace)
                && let Some(word) = text[at + 1..].split(char::is_whitespace).next().filter(|w| !w.is_empty())
            {
                read.names.push(word.to_string());
            }
        }
        for (member, name) in found.into_iter().flat_map(|name| &held[name]) {
            read.members.insert(member.clone());
            read.names.push(name.clone());
        }
        read
    }

    pub(crate) fn include(&self, member: &str) -> bool {
        self.everyone
            || self.members.contains(member)
            || self.reply_author.as_deref().is_some_and(|a| super::resolver::same_identity(a, member))
    }
}

/// Whether stored posts of one server mention `me`, for the unread recount and the
/// highlight: many posts are judged at once, so the server's names are read from the store
/// at most once, and only when a post may name someone.
pub(crate) struct StoredPostJudge<'a> {
    store: &'a crate::storage::MessageStore,
    server_id: &'a str,
    me: &'a str,
    names: OnceCell<MemberNames>,
}

impl<'a> StoredPostJudge<'a> {
    pub(crate) fn new(store: &'a crate::storage::MessageStore, server_id: &'a str, me: &'a str) -> Self {
        Self { store, server_id, me, names: OnceCell::new() }
    }

    pub(crate) fn mentions_me(&self, text: &str, reply_author: Option<String>) -> bool {
        PostMentions::read_among(text, reply_author, || self.names.get_or_init(|| self.read_names())).include(self.me)
    }

    /// A meeting has no stored server: there only our own names are known.
    fn read_names(&self) -> MemberNames {
        let server = self.store.load_server_state(self.server_id).ok().flatten()
            .and_then(|json| serde_json::from_str::<ServerState>(&json).ok())
            .unwrap_or_else(|| ServerState::skeleton(self.server_id.into()));
        let profile_names = self.store.profile_display_names().unwrap_or_default();
        let mut names = MemberNames::of(&server, &profile_names);
        if !server.members.contains_key(self.me) {
            names.add(&server, self.me, &profile_names);
        }
        names
    }
}

/// Whether a hint's names hold one of `member`'s. A sender before 0.15.2 lists the bare
/// word after each `@`, the punctuation behind it included, and never a name with a space.
pub(crate) fn hint_names_member(
    server: &ServerState,
    member: &str,
    names: &[String],
    profile_name: Option<&str>,
) -> bool {
    let own: Vec<String> = names_of(server, member, profile_name).iter().map(|n| n.to_lowercase()).collect();
    names.iter().map(|n| n.trim().to_lowercase()).any(|n| {
        let bare = n.trim_end_matches(|c| !in_word(c));
        own.iter().any(|o| *o == n || o == bare)
    })
}

/// The stored profile names, or none when the store will not read.
pub(crate) fn stored_profile_names(db_path: &str, db_passphrase: &str) -> HashMap<String, String> {
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .and_then(|s| s.profile_display_names())
        .unwrap_or_default()
}

/// Every name a composer may write for `member`: the profile name, the server nickname,
/// and for someone with neither the short id Dart shows (`shortPeerLabel`) or the one the
/// server state holds, which is never a person's name.
fn names_of(server: &ServerState, member: &str, profile_name: Option<&str>) -> Vec<String> {
    let nickname = server.nicknames.get(member).map(|n| n.read().to_string());
    let state_name = server.members.get(member).map(|m| m.display_name.clone());
    let mut names: Vec<String> = [profile_name.map(str::to_string), nickname, state_name, Some(short_label(member))]
        .into_iter()
        .flatten()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

fn short_label(peer_id: &str) -> String {
    match (peer_id.get(..4), peer_id.len().checked_sub(10).and_then(|from| peer_id.get(from..))) {
        (Some(start), Some(end)) if peer_id.len() > 16 => format!("{start}…{end}"),
        _ => peer_id.to_string(),
    }
}

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The longest of `held` that `rest` begins with and that does not end inside a longer
/// word. A search by prefix, never a walk over every name: a member can fill a post with
/// `@`s, and every receiver reads it on its event loop.
fn longest_whole_name<'a, V>(held: &'a BTreeMap<String, V>, rest: &str) -> Option<&'a str> {
    let mut head = rest;
    loop {
        // Every held name `head` begins with sorts at or before it and begins `name` too.
        let (name, _) = held.range::<str, _>((Bound::Unbounded, Bound::Included(head))).next_back()?;
        let shared: usize = name.chars().zip(head.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
        if shared < name.len() {
            head = &head[..shared];
            continue;
        }
        if !rest[shared..].chars().next().is_some_and(in_word) {
            return Some(name);
        }
        head = &head[..name.char_indices().next_back()?.0];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "12D3KooWownerownerownerowner";

    /// A server of `people` by (master, profile name), and the profile names.
    fn server(people: &[(&str, &str)]) -> (ServerState, HashMap<String, String>) {
        let mut state = ServerState::new("srv".into(), "s".into(), OWNER.into());
        for (id, _) in people {
            state.members.insert(id.to_string(), crate::crdt::server_state::MemberInfo {
                peer_id: id.to_string(),
                display_name: crate::node::join_verdict::admission_name(id),
            });
        }
        (state, people.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect())
    }

    fn mentioned(people: &[(&str, &str)], text: &str) -> Vec<String> {
        let (state, names) = server(people);
        let read = PostMentions::read(&state, text, None, || names);
        people.iter().filter(|(id, _)| read.include(id)).map(|(id, _)| id.to_string()).collect()
    }

    /// An @name counts whole, as the composer writes it, never inside a longer word on
    /// either side.
    #[test]
    fn an_at_name_counts_only_as_a_whole_mention() {
        let hit = |name: &str, text: &str| !mentioned(&[("m", name)], text).is_empty();
        assert!(hit("Vitalik Pro", "hey @Vitalik Pro, look"));
        assert!(hit("vitalik pro", "@VITALIK PRO"));
        assert!(hit("zoë", "@Zoë!"));
        assert!(hit("Vitalik Pro", "@Vitalik @Vitalik Pro"), "a later occurrence");
        assert!(hit("ann", "İİİ @Ann"), "lowercasing moved the byte offsets");
        assert!(!hit("Vitalik Pro", "@Vitalik Professional"));
        assert!(!hit("Vitalik", "@Vitalik_Pro"));
        assert!(!hit("Vitalik", "x@Vitalik"));
        assert!(!hit("Vitalik Pro", "Vitalik Pro"));
        assert!(!hit(" ", "@ "), "an empty name names nobody");

        let (state, _) = server(&[]);
        let read = |text: &str, reply: Option<&str>, names: &[(&str, &str)]| {
            let names = names.iter().map(|(id, n)| (id.to_string(), n.to_string())).collect();
            PostMentions::read(&state, text, reply.map(str::to_string), || names).include(OWNER)
        };
        assert!(read("@Vit hi", None, &[(OWNER, "Vit")]), "the profile name");
        assert!(!read("@Vit hi", None, &[]), "the server state holds a short id");
        assert!(read("@12D3…ownerowner hi", None, &[]), "the short id a composer writes for someone with no name");
        assert!(read("@everyone", None, &[]));
        assert!(read("a reply", Some(OWNER), &[]));
        assert!(!read("a reply", Some("someone else"), &[(OWNER, "Vit")]));
    }

    /// "@Alex Smith" names Alex Smith alone, not the Alex his name begins with.
    #[test]
    fn the_longest_member_name_at_an_at_wins() {
        let people = [("a", "Alex"), ("s", "Alex Smith"), ("t", "Alex Smithson"), ("twin", "alex")];
        assert_eq!(mentioned(&people, "@Alex Smith hi"), ["s"]);
        assert_eq!(mentioned(&people, "@alex smithson"), ["t"]);
        assert_eq!(mentioned(&people, "@Alex, hi"), ["a", "twin"], "everyone of that name");
        assert_eq!(mentioned(&people, "@Alex Smithers"), ["a", "twin"], "a longer name that does not end there");
        assert_eq!(mentioned(&people, "@Alex Smith and @Alex"), ["a", "s", "twin"]);
        assert_eq!(mentioned(&people[..1], "@Alex Smith hi"), ["a"], "a name we do not hold outranks nothing");

        let (mut state, names) = server(&people);
        let nick = crate::crdt::admin_lww::AdminLwwReg::new("Alex the Great".to_string(), crate::crdt::hlc::Hlc::new("a".into()).latest().clone(), 1);
        state.nicknames.insert("a".into(), nick);
        let read = PostMentions::read(&state, "@Alex the Great", None, || names);
        assert!(read.include("a") && !read.include("twin"), "a nickname outranks like any name");
    }

    /// The cases the Dart side reads too (`test/mention_vectors.json`): the tag drawn
    /// inside a message names whoever this rule says is mentioned.
    #[test]
    fn the_shared_vectors_name_the_same_people() {
        let raw = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/mention_vectors.json"),
        )
        .expect("read mention_vectors.json");
        let doc: serde_json::Value = serde_json::from_str(&raw).expect("parse mention_vectors.json");
        let cases = doc["cases"].as_array().expect("cases");
        assert!(cases.len() > 20);
        for case in cases {
            let text = case["text"].as_str().unwrap();
            let held: Vec<(&str, Vec<&str>)> = case["people"].as_object().unwrap().iter()
                .map(|(id, names)| (id.as_str(), names.as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect()))
                .collect();
            let profiles: Vec<(&str, &str)> = held.iter().map(|(id, names)| (*id, names[0])).collect();
            let (mut state, names) = server(&profiles);
            for (id, all) in &held {
                if let Some(nickname) = all.get(1) {
                    let clock = crate::crdt::hlc::Hlc::new(id.to_string()).latest().clone();
                    state.nicknames.insert(id.to_string(), crate::crdt::admin_lww::AdminLwwReg::new(nickname.to_string(), clock, 1));
                }
            }
            let read = PostMentions::read(&state, text, None, || names);
            let named: Vec<&str> = held.iter().map(|(id, _)| *id).filter(|id| read.include(id)).collect();
            let expected: Vec<&str> = case["named"].as_array().unwrap().iter().map(|id| id.as_str().unwrap()).collect();
            assert_eq!(named, expected, "{text}");
            assert_eq!(read.everyone, case["everyone"].as_bool().unwrap_or(false), "{text}");
        }
    }

    /// The prefix search agrees with a plain walk over every name.
    #[test]
    fn the_prefix_search_finds_what_a_walk_would() {
        let mut seed = 7u32;
        let mut word = |max: u32| -> String {
            let mut next = || { seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345); seed >> 16 };
            (0..=next() % max).map(|_| ['a', 'b', ' ', 'é', ','][(next() % 5) as usize]).collect()
        };
        for _ in 0..5_000 {
            let held: BTreeMap<String, ()> = (0..6).map(|_| (word(4), ())).collect();
            let rest = word(7);
            let walk = held.keys()
                .filter(|n| rest.starts_with(*n) && !rest[n.len()..].chars().next().is_some_and(in_word))
                .max_by_key(|n| n.len());
            assert_eq!(longest_whole_name(&held, &rest), walk.map(String::as_str), "{held:?} in {rest:?}");
        }
    }

    /// The hint lists whole names, so an app before 0.15.2 (which looks its own name up in
    /// the list as it is) counts a name with a space or a comma behind it too.
    #[test]
    fn a_hint_lists_whole_names_and_bare_words_for_the_rest() {
        let (state, names) = server(&[("a", "Alex"), ("s", "Alex Smith")]);
        let listed = |text: &str| PostMentions::read(&state, text, None, || names.clone()).names;
        assert_eq!(listed("@alex smith, and @Nobody, (@x) mail@x"), ["Nobody,", "Alex Smith"]);
        assert_eq!(listed("@Alex @Alex"), ["Alex"]);
        assert!(listed("plain").is_empty() && listed("@everyone @Alex").is_empty());

        let hit = |name: &str, listed: &[&str]| {
            let listed: Vec<String> = listed.iter().map(|n| n.to_string()).collect();
            hint_names_member(&state, "a", &listed, Some(name))
        };
        assert!(hit("Alex Smith", &["Alex Smith"]) && hit("alex smith", &["Alex Smith"]));
        assert!(!hit("Alex", &["Alex Smith"]), "a whole longer name is someone else's");
        assert!(hit("Alex", &["alex,"]), "an older sender's bare word keeps its comma");
        assert!(!hit("Alex", &["Alexander"]) && !hit("Alex", &[]));
    }

    /// A member can fill a post with `@`s that each begin a held name.
    #[test]
    fn a_post_full_of_ats_reads_in_bounded_time() {
        let ids: Vec<String> = (0..3_000).map(|i| format!("id{i}")).collect();
        let named: Vec<String> = (0..3_000).map(|i| format!("a {i:05}")).collect();
        let people: Vec<(&str, &str)> = ids.iter().zip(&named).map(|(i, n)| (i.as_str(), n.as_str())).collect();
        let (state, names) = server(&people);
        for text in ["@a ".repeat(21_000), "@".repeat(64_000), "@a 0000".repeat(9_000)] {
            let started = std::time::Instant::now();
            let names = names.clone();
            let _ = PostMentions::read(&state, &text, None, || names);
            assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
        }
    }
}
