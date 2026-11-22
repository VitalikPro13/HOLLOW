use super::*;

#[test]
fn s5_sends_allowed_is_false_before_the_relay_answers() {
    let d = "12D3KooWs5FloorUnknown";
    assert!(!sends_allowed(d), "no session yet: v2/v3");
    note_relay_floor(d, Some(V4_FLOOR));
    assert!(sends_allowed(d));
    note_relay_floor(d, None);
    assert!(!sends_allowed(d), "the session ended: unknown again");
}

#[test]
fn s5_sends_stay_v2_on_a_relay_that_admits_old_clients() {
    let d = "12D3KooWs5FloorAdmit";
    note_relay_floor(d, Some(14));
    assert!(!sends_allowed(d), "a relay that lets 0.14 in");
    note_relay_floor(d, Some(16));
    assert!(sends_allowed(d));
    assert!(!sends_allowed("12D3KooWs5FloorOther"), "per device: another node's relay says nothing here");
    note_relay_floor(d, None);
}

#[test]
fn s5_wants_blob_needs_the_floor_a_dm_a_whole_file_and_our_node() {
    let d = "12D3KooWs5Wants";
    let store = crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    note_relay_floor(d, Some(V4_FLOOR));
    // No node configured: never, whatever else holds.
    assert!(wants_blob(&store, "12D3KooWs5Master", d, true, false, 10).is_none());
    note_relay_floor(d, None);
}

struct Counting(Arc<Mutex<Vec<String>>>);

impl BlobPlacer for Counting {
    fn place(&self, job: PlaceJob) -> PlaceFuture {
        self.0.lock().unwrap().push(format!("{}:{}", job.device, job.fid));
        Box::pin(async {})
    }
}

#[tokio::test]
async fn s5_placers_are_per_device() {
    let (a, b) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    set_placer("dev-a", Some(Arc::new(Counting(a.clone()))));
    set_placer("dev-b", Some(Arc::new(Counting(b.clone()))));
    let job = |device: &str, fid: &str| {
        let (_, sealed) = seal_for_send(b"x", true);
        let s = sealed.unwrap().sealed;
        PlaceJob {
            fid: fid.into(), node: NodeAddr { key: "11".repeat(32), endpoint: "https://n".into() }, id: s.id,
            index: s.index, key: s.key, prefix: s.prefix, size: 1, source: "/x".into(), local_master: "m".into(),
            device: device.into(), db_path: "p".into(), db_passphrase: "q".into(),
        }
    };
    enqueue(job("dev-a", "f1"));
    enqueue(job("dev-b", "f2"));
    enqueue(job("dev-c", "f3"));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(*a.lock().unwrap(), vec!["dev-a:f1"]);
    assert_eq!(*b.lock().unwrap(), vec!["dev-b:f2"]);
    set_placer("dev-a", None);
    set_placer("dev-b", None);
}

/// Review S5 8e: the push fetch logs in as the same device as the main node, so only the main
/// node's session may write the relay floor.
#[test]
fn s5_only_the_main_nodes_session_writes_the_relay_floor() {
    let read = |rel: &str| {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node").join(rel))
            .unwrap()
            .replace("\r\n", "\n")
    };
    assert!(!read("fetch.rs").contains("note_relay_floor"), "the push fetch writes no relay floor");
    let ws = read("ws_client.rs");
    let login = &ws[ws.find("async fn connect_and_auth(").expect("the shared login")..];
    let login = &login[..login.find("\n}\n").expect("its end")];
    assert!(!login.contains("note_relay_floor"), "the login the push fetch shares writes no relay floor");
}
