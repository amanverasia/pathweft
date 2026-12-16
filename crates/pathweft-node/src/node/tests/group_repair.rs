//! E-7 part 2c, step 5 (desktop node): recovery of a mutual admin removal through the owner
//! repair import, with no network path for the removed peer. Every node here runs in this
//! process; nothing uses a device.
use super::*;
use crate::groups::Operation;
use std::collections::BTreeSet;

async fn start(peer: &mut Peer, contacts: &[&Peer], direct: bool) {
    let routes = contacts
        .iter()
        .filter(|_| direct)
        .map(|other| Route {
            destination: other.id,
            via: other.addr,
            expected_peer: None,
        })
        .collect();
    start_manual_peer(peer, contacts, routes, true, false).await;
}

/// Start a node with automatic group-message catch-up quiet from before its workers run.
async fn start_quiet(peer: &mut Peer, contacts: &[&Peer], direct: bool) {
    let routes = contacts
        .iter()
        .filter(|_| direct)
        .map(|other| Route {
            destination: other.id,
            via: other.addr,
            expected_peer: None,
        })
        .collect();
    start_manual_peer_quiet(peer, contacts, routes, true, false).await;
}

async fn request(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

async fn failure(peer: &Peer, request: Request) -> String {
    let response = peer.node().request(request).await;
    assert!(!response.ok, "the request should have been refused");
    response.error.unwrap()
}

async fn create(peer: &Peer) -> NodeId {
    let value = request(
        peer,
        Request::GroupCreate {
            name: "Repair".into(),
            channel: "test.repair".parse().unwrap(),
        },
    )
    .await;
    serde_json::from_value(value["group"].clone()).unwrap()
}

async fn events(peer: &Peer, group: NodeId) -> Vec<String> {
    let value = request(peer, Request::GroupExport { group, start: 0 }).await;
    serde_json::from_value(value["events"].clone()).unwrap()
}

fn event_id(wire: &str) -> String {
    hex::encode(
        pathweft_core::group::Event::decode(&hex::decode(wire).unwrap())
            .unwrap()
            .id(),
    )
}

/// Copy a group from one node to another as the owner would: ordinary ingest, three at a time.
async fn seed(from: &Peer, to: &Peer, group: NodeId) {
    for chunk in events(from, group).await.chunks(3) {
        request(
            to,
            Request::GroupIngest {
                group,
                contact: from.id,
                events: chunk.to_vec(),
            },
        )
        .await;
    }
}

/// Every group copy waiting in the node's outbox, whoever it is for.
fn group_copies(peer: &Peer) -> Vec<Uuid> {
    peer.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "group_log")
        .map(|row| serde_json::from_value(row["message_id"].clone()).unwrap())
        .collect()
}

/// Let every waiting group copy expire: cancel it and sweep the outbox, which is what a lifetime
/// of 24 hours does without the wait.
async fn expire_group_copies(peer: &Peer) {
    for message_id in group_copies(peer) {
        request(peer, Request::Cancel { message_id }).await;
    }
    peer.node().state.expire_app_outbox();
    assert!(group_copies(peer).is_empty());
    let owed = peer
        .node()
        .state
        .group_operation_raw(None, Operation::OwedGroups)
        .await
        .unwrap();
    for group in owed.as_array().unwrap() {
        let group: NodeId = serde_json::from_value(group.clone()).unwrap();
        let owed = peer
            .node()
            .state
            .group_operation_raw(Some(group), Operation::Owed)
            .await
            .unwrap();
        assert!(owed["peers"].as_object().unwrap().is_empty(), "{owed}");
    }
}

async fn settled(peer: &Peer) {
    sleep(Duration::from_millis(1500)).await;
    assert!(group_copies(peer).is_empty(), "{}", peer.node().status());
    let network = &peer.node().status()["group_network"];
    assert_eq!(network["sent"], 0, "{network}");
    assert_eq!(network["received"], 0, "{network}");
    assert_eq!(network["summaries_sent"], 0, "{network}");
    assert_eq!(network["summaries_received"], 0, "{network}");
    let exchange = &peer.node().status()["group_only_exchange"];
    assert_eq!(exchange["routes"], 0, "{exchange}");
    assert_eq!(exchange["sent"], 0, "{exchange}");
}

fn group_files(peer: &Peer) -> Vec<String> {
    let directory = storage::state_path(&peer.node().state.control_socket, ".groups").unwrap();
    let mut names: Vec<String> = fs::read_dir(directory)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

async fn show(peer: &Peer, group: NodeId) -> Value {
    let mut start = 0;
    let mut reports = Vec::new();
    loop {
        let mut page = request(peer, Request::GroupShow { group, start }).await;
        reports.append(page["reports"].as_array_mut().unwrap());
        match page["next_start"].as_u64() {
            Some(next) => start = usize::try_from(next).unwrap(),
            None => {
                page["reports"] = json!(reports);
                return page;
            }
        }
    }
}

fn members(show: &Value) -> Vec<String> {
    let mut ids: Vec<String> = show["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["member"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

/// The copies `to` lacks, parents first, as repair imports of at most three.
async fn repair(to: &Peer, group: NodeId, copies: &[String]) -> Vec<Value> {
    let mut replies = Vec::new();
    for chunk in copies.chunks(3) {
        replies.push(
            request(
                to,
                Request::GroupRepairImport {
                    group,
                    events: chunk.to_vec(),
                },
            )
            .await,
        );
    }
    replies
}

/// Two admins, `a` and `b`, remove each other while apart. Both removal copies expire. Both nodes
/// are then started again with routes to each other. Returns both nodes, the group, the events
/// both held before the removals and what each node held afterwards.
struct Duel {
    a: Peer,
    b: Peer,
    group: NodeId,
    shared: Vec<String>,
    a_log: Vec<String>,
    b_log: Vec<String>,
}

/// With `ancestor`, `b` first writes one more event that `a` never receives, so that `b`'s removal
/// cites an event `a` lacks.
async fn duel(ancestor: bool) -> Duel {
    let (mut a, mut b, extra) = (Peer::new("a"), Peer::new("b"), Peer::new("extra"));
    start(&mut a, &[&b], false).await;
    start(&mut b, &[&a, &extra], false).await;
    let group = create(&a).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    seed(&a, &b, group).await;
    let shared = events(&a, group).await;
    if ancestor {
        request(
            &b,
            Request::GroupAdd {
                group,
                contact: extra.id,
                label: String::new(),
            },
        )
        .await;
    }
    // Neither node is routed, so each removal copy waits in its own outbox.
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    request(
        &b,
        Request::GroupRemove {
            group,
            member: a.id,
        },
    )
    .await;
    expire_group_copies(&a).await;
    expire_group_copies(&b).await;
    let (a_log, b_log) = (events(&a, group).await, events(&b, group).await);
    a.stop().await;
    b.stop().await;
    // Both come back with routes to each other. Neither considers the other a member, so nothing
    // is sent, and the exception that would let the removal copies out again does not exist.
    start(&mut a, &[&b], true).await;
    start(&mut b, &[&a, &extra], true).await;
    let duel = Duel {
        a,
        b,
        group,
        shared,
        a_log,
        b_log,
    };
    settled(&duel.a).await;
    settled(&duel.b).await;
    assert_ne!(events(&duel.a, group).await, events(&duel.b, group).await);
    assert_eq!(
        members(&show(&duel.a, group).await),
        [duel.a.id.to_string()]
    );
    // b's own view: itself, and the extra member it added when `ancestor` is set.
    let mut expected = vec![duel.b.id.to_string()];
    if ancestor {
        expected.push(extra.id.to_string());
        expected.sort();
    }
    assert_eq!(members(&show(&duel.b, group).await), expected);
    duel
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mutual_removal_is_settled_by_repair_from_retained_history() {
    let mut duel = duel(false).await;
    let (a, b, group) = (&duel.a, &duel.b, duel.group);
    let files = (group_files(a), group_files(b));
    let sent = |peer: &Peer| peer.node().status()["group_network"]["sent"].clone();
    // The owners exchange what each holds. The create event is skipped: both have it.
    let for_b: Vec<_> = duel
        .a_log
        .iter()
        .filter(|wire| !duel.shared.contains(wire))
        .cloned()
        .collect();
    let for_a: Vec<_> = duel
        .b_log
        .iter()
        .filter(|wire| !duel.shared.contains(wire))
        .cloned()
        .collect();
    let b_verdicts = repair(b, group, &for_b).await;
    let a_verdicts = repair(a, group, &for_a).await;
    for replies in [&b_verdicts, &a_verdicts] {
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["waiting"], 0);
        assert_eq!(replies[0]["missing"], 0);
    }
    let (a_show, b_show) = (show(a, group).await, show(b, group).await);
    assert_eq!(members(&a_show), members(&b_show));
    assert_eq!(members(&a_show).len(), 1);
    assert_eq!(
        events(a, group).await.into_iter().collect::<BTreeSet<_>>(),
        events(b, group).await.into_iter().collect::<BTreeSet<_>>()
    );
    let senior = |show: &Value| -> Vec<(String, bool, bool)> {
        show["reports"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == "mutual_removal")
            .map(|row| {
                (
                    row["event"].as_str().unwrap().to_owned(),
                    row["senior"] == true,
                    row["accepted"] == true,
                )
            })
            .collect()
    };
    assert_eq!(senior(&a_show), senior(&b_show));
    assert_eq!(senior(&a_show).len(), 2);
    assert!(
        senior(&a_show)
            .iter()
            .all(|(_, senior, accepted)| senior == accepted)
    );
    assert_eq!(senior(&a_show).iter().filter(|row| row.1).count(), 1);
    // No new group file, no route, no copy, no packet: repair alone opens nothing.
    assert_eq!((group_files(a), group_files(b)), files);
    assert_eq!(sent(a), 0);
    assert_eq!(sent(b), 0);
    settled(a).await;
    settled(b).await;
    // And nothing starts after a restart either.
    duel.a.stop().await;
    duel.b.stop().await;
    start(&mut duel.a, &[&duel.b], true).await;
    start(&mut duel.b, &[&duel.a], true).await;
    settled(&duel.a).await;
    settled(&duel.b).await;
    assert_eq!(members(&show(&duel.a, group).await), members(&a_show));
    assert_eq!(members(&show(&duel.b, group).await), members(&b_show));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_with_a_missing_ancestor_reports_the_gap_and_finishes_when_it_arrives() {
    let mut duel = duel(true).await;
    let (a, b, group) = (&duel.a, &duel.b, duel.group);
    // b's own events after the shared ones: the extra add, then the removal that cites it.
    let ordered: Vec<_> = duel
        .b_log
        .iter()
        .filter(|wire| !duel.shared.contains(wire))
        .cloned()
        .collect();
    assert_eq!(ordered.len(), 2);
    let (extra, removal) = (ordered[0].clone(), ordered[1].clone());
    // The removal first: it waits and claims nothing, and its one missing parent is named.
    let first = repair(a, group, std::slice::from_ref(&removal)).await;
    assert_eq!(first[0]["verdicts"][0]["verdict"], "buffered");
    assert_eq!(first[0]["waiting"], 1);
    assert_eq!(first[0]["missing"], 1);
    let shown = show(a, group).await;
    assert_eq!(shown["counts"]["waiting"], 1);
    assert_eq!(shown["counts"]["missing"], 1);
    let gaps: Vec<_> = shown["reports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["report"] == "log_gap")
        .map(|row| row["missing"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(gaps, [event_id(&extra)]);
    assert!(!events(a, group).await.contains(&removal));
    // The status counts the same gap, and the gap survives a restart of the node.
    let network = a.node().status()["group_network"].clone();
    assert_eq!(
        (network["waiting"].clone(), network["missing"].clone()),
        (json!(1), json!(1))
    );
    duel.a.stop().await;
    start(&mut duel.a, &[&duel.b], true).await;
    let a = &duel.a;
    assert_eq!(show(a, group).await["counts"]["missing"], 1);
    // Members are unchanged while the evidence is incomplete: no current-member bypass.
    assert_eq!(members(&show(a, group).await), [a.id.to_string()]);
    let done = repair(a, group, &[extra]).await;
    assert_eq!(done[0]["waiting"], 0);
    assert_eq!(done[0]["missing"], 0);
    assert!(events(a, group).await.contains(&removal));
    let network = a.node().status()["group_network"].clone();
    assert_eq!(
        (network["waiting"].clone(), network["missing"].clone()),
        (json!(0), json!(0))
    );
    let (a_show, b_show) = (show(a, group).await, show(b, group).await);
    assert_eq!(a_show["counts"]["missing"], 0);
    let _ = b_show;
    settled(a).await;
    settled(b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_both_removals_absent_a_third_node_invents_nothing_and_reports_no_gap() {
    let duel = duel(false).await;
    let (a, b, group) = (&duel.a, &duel.b, duel.group);
    // A third member never saw either removal. It holds only the shared history.
    let mut third = Peer::new("third");
    start(&mut third, &[a, b], false).await;
    let create_and_two = duel.shared.clone();
    for chunk in create_and_two.chunks(3) {
        request(
            &third,
            Request::GroupIngest {
                group,
                contact: a.id,
                events: chunk.to_vec(),
            },
        )
        .await;
    }
    let before = show(&third, group).await;
    // It is handed every copy that does exist except the two removals.
    let replies = repair(&third, group, &duel.shared).await;
    for reply in &replies {
        for verdict in reply["verdicts"].as_array().unwrap() {
            assert_eq!(verdict["verdict"], "duplicate");
        }
    }
    let after = show(&third, group).await;
    // A zero gap count says only that nothing it holds names a missing event; it is no proof
    // that the history is complete, and nothing is made up to fill it.
    assert_eq!(after["counts"]["missing"], 0);
    assert_eq!(after["counts"]["waiting"], 0);
    assert!(
        after["reports"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["report"] != "conflict" && row["report"] != "log_gap")
    );
    assert_eq!(members(&after), members(&before));
    assert_eq!(members(&after).len(), 2);
    assert_eq!(events(&third, group).await, duel.shared);
    assert_eq!(group_files(&third).len(), 1);
    settled(&third).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_alone_between_current_members_starts_no_exchange_even_after_restart() {
    let (mut a, mut b, extra) = (Peer::new("a"), Peer::new("b"), Peer::new("extra"));
    start_quiet(&mut a, &[&b], false).await;
    start_quiet(&mut b, &[&a, &extra], false).await;
    let group = create(&a).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    seed(&a, &b, group).await;
    let shared = events(&a, group).await;
    // b adds one more member while apart from a.
    request(
        &b,
        Request::GroupAdd {
            group,
            contact: extra.id,
            label: String::new(),
        },
    )
    .await;
    expire_group_copies(&a).await;
    expire_group_copies(&b).await;
    let b_log = events(&b, group).await;
    a.stop().await;
    b.stop().await;
    // Both are routed and both are still current members of each other's view.
    start_quiet(&mut a, &[&b], true).await;
    // This test is about owner repair alone, not catch-up: both restarts keep automatic
    // catch-up membership announcements off so they do not stand in for the repair.
    start_quiet(&mut b, &[&a, &extra], true).await;
    settled(&a).await;
    let new: Vec<_> = b_log
        .iter()
        .filter(|wire| !shared.contains(wire))
        .cloned()
        .collect();
    assert_eq!(new.len(), 1);
    let reply = repair(&a, group, &new).await;
    assert_eq!(reply[0]["verdicts"][0]["verdict"], "accepted");
    assert_eq!(events(&a, group).await.len(), events(&b, group).await.len());
    // The repair caused no summary, batch, route or session, on either node.
    settled(&a).await;
    settled(&b).await;
    a.stop().await;
    start_quiet(&mut a, &[&b], true).await;
    settled(&a).await;
    settled(&b).await;
    assert_eq!(group_files(&a).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_refuses_unknown_wrong_oversize_and_unheld_input() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false).await;
    let group = create(&a).await;
    let log = events(&a, group).await;
    let files = group_files(&a);
    let stranger: NodeId = hex::encode([3_u8; 32]).parse().unwrap();
    let error = failure(
        &a,
        Request::GroupRepairImport {
            group: stranger,
            events: log.clone(),
        },
    )
    .await;
    assert_eq!(error, "unknown group");
    assert_eq!(group_files(&a), files);
    let error = failure(
        &a,
        Request::GroupRepairImport {
            group,
            events: vec![log[0].clone(); 4],
        },
    )
    .await;
    assert!(error.contains("one to three"), "{error}");
    let error = failure(
        &a,
        Request::GroupRepairImport {
            group,
            events: Vec::new(),
        },
    )
    .await;
    assert!(error.contains("one to three"), "{error}");
    // One copy that is too long to be an event gets its own verdict.
    let reply = request(
        &a,
        Request::GroupRepairImport {
            group,
            events: vec![hex::encode(vec![0_u8; 521])],
        },
    )
    .await;
    assert_eq!(reply["verdicts"][0]["verdict"], "malformed");
    assert_eq!(reply["verdicts"][0]["reason"], "oversize");
    // A group that is only an invitation reservation has no file: nothing to repair into.
    assert_eq!(group_files(&a).len(), 1);
}
