use super::*;

#[test]
fn policy_read_yields_and_observes_the_completed_network_transaction() {
    let root = std::env::temp_dir().join(format!("pw-policy-{}", uuid::Uuid::new_v4()));
    let shared = Arc::new(Shared::default());
    let rt = Builder::new_current_thread().build().unwrap();
    rt.block_on(async {
        let mut input = shared.inputs.lock().await;
        let read = read_policy(&shared, &root);
        tokio::pin!(read);
        // Poll first on the sole runtime thread while the bridge owns inputs.
        tokio::select! {
            biased;
            _ = &mut read => panic!("read bypassed the transaction"),
            _ = tokio::task::yield_now() => {}
        }
        input.facts = Some(NetworkFacts {
            handle: "new-network".into(),
            ..Default::default()
        });
        input.changed = true;
        input.refresh_routes = true;
        drop(input);
        let (_, facts, refresh) = read.await.unwrap();
        assert_eq!(facts.handle, "new-network");
        assert!(refresh);
        assert!(!shared.inputs.lock().await.changed);
    });
}

#[test]
fn only_current_open_host_checks_can_change_the_installed_revision() {
    let root = std::env::temp_dir().join(format!("pw-policy-{}", uuid::Uuid::new_v4()));
    let shared = Arc::new(Shared::default());
    let rt = Builder::new_current_thread().build().unwrap();
    let mut p = Policy::load(&root).unwrap();
    p.enabled = true;
    let url = p.relays[0].url.clone();
    let revision = p.save(&root).unwrap();
    let record = |rev, result| {
        rt.block_on(persist_check(
            &shared,
            &root,
            (url.clone(), rev, Some(result)),
        ));
    };
    record(revision - 1, Qualification::Open);
    assert!(!shared.inputs.blocking_lock().changed);
    assert_eq!(Policy::load(&root).unwrap().revision, revision);

    record(revision, Qualification::Open);
    assert!(shared.inputs.blocking_lock().changed);
    let (p, _, _) = rt.block_on(read_policy(&shared, &root)).unwrap();
    assert_eq!(p.revision, revision + 1);
    assert_eq!(p.eligible(), vec![url.clone()]);

    shared.inputs.blocking_lock().closed = true;
    record(p.revision, Qualification::NotStored);
    assert!(rt.block_on(read_policy(&shared, &root)).is_none());
    assert_eq!(Policy::load(&root).unwrap().revision, p.revision);
    std::fs::remove_dir_all(root).unwrap();
}
