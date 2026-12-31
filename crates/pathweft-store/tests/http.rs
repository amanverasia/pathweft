mod common;

use std::time::Duration;

use common::*;
use pathweft_store::store::MIN_OBJECT_CHARGE;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DAY: u64 = 24 * 3600;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_unknown_and_traversal() {
    let server = TestServer::start(|_| {}, None).await;
    let h = health(server.addr).await;
    assert_eq!(h.status, 200);
    assert!(h.body.is_empty());

    for raw in [
        "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/../../etc/passwd HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/%2e%2e%2f%2e%2e%2fetc%2fpasswd HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/0123456789ABCDEF0123456789ABCDEF HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/0123456789abcdef0123456789abcde HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/0123456789abcdef0123456789abcdef0 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/0123456789abcdef0123456789abcdef/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v1/o/0123456789abcdef0123456789abcdef?x=1 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        "GET /v2/o/0123456789abcdef0123456789abcdef HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    ] {
        let response = request(server.addr, raw.as_bytes()).await;
        assert_eq!(response.status, 404, "raw {raw:?}");
        assert!(response.body.is_empty());
    }
    let not_found = get(server.addr, &test_id(999), None).await;
    assert_eq!(not_found.status, 404);

    let post_health = request(
        server.addr,
        b"POST /v1/health HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(post_health.status, 405);
    let post_object = request(
        server.addr,
        format!(
            "POST /v1/o/{} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            test_id(1)
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(post_object.status, 405);

    // A traversal attempt must not create a file outside the data folder.
    let put_bad = request(
        server.addr,
        b"PUT /v1/o/../../escaped HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nX-Delete-Hash: 0000000000000000000000000000000000000000000000000000000000000000\r\n\r\nx",
    )
    .await;
    assert_eq!(put_bad.status, 404);
    assert!(!server.dir.parent().unwrap().join("escaped").exists());
    assert_eq!(get(server.addr, &test_id(999), None).await.status, 404);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_get_delete_and_all_status_codes() {
    let server = TestServer::start(|_| {}, None).await;
    let id = test_id(1);
    let token = test_token(11);
    let body = b"0123456789";

    assert_eq!(put(server.addr, &id, &token, body).await.status, 201);
    assert_eq!(put(server.addr, &id, &token, body).await.status, 409);

    let got = get(server.addr, &id, None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body, body);
    assert_eq!(got.header("content-length"), Some("10"));
    assert_eq!(got.header("accept-ranges"), Some("bytes"));

    assert_eq!(
        delete(server.addr, &id, Some(&test_token(99))).await.status,
        403
    );
    assert_eq!(delete(server.addr, &id, Some("zz")).await.status, 403);
    assert_eq!(delete(server.addr, &id, None).await.status, 403);
    assert_eq!(get(server.addr, &id, None).await.status, 200);
    assert_eq!(delete(server.addr, &id, Some(&token)).await.status, 204);
    assert_eq!(get(server.addr, &id, None).await.status, 404);
    // Already gone: 204 even without a token.
    assert_eq!(delete(server.addr, &id, None).await.status, 204);
    assert_eq!(
        delete(server.addr, &test_id(2), Some(&token)).await.status,
        204
    );

    // Same 404 shape for never existed, deleted and later expired.
    let missing = get(server.addr, &test_id(3), None).await;
    let deleted = get(server.addr, &id, None).await;
    assert_eq!(missing.status, 404);
    assert_eq!(deleted.status, 404);
    assert_eq!(missing.body, deleted.body);
    assert_eq!(
        missing.header("content-length"),
        deleted.header("content-length")
    );

    // Bad PUT headers.
    let missing_cl = request(
        server.addr,
        format!(
            "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nX-Delete-Hash: {}\r\nConnection: close\r\n\r\n",
            delete_hash(&token)
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(missing_cl.status, 411);

    let chunked = request(
        server.addr,
        format!(
            "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nX-Delete-Hash: {}\r\nConnection: close\r\n\r\n0\r\n\r\n",
            delete_hash(&token)
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(chunked.status, 411);

    let both_framing = request(
        server.addr,
        format!(
            "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\nX-Delete-Hash: {}\r\nConnection: close\r\n\r\n0\r\n\r\n",
            delete_hash(&token)
        )
        .as_bytes(),
    )
    .await;
    assert!(
        matches!(both_framing.status, 400 | 411),
        "got {}",
        both_framing.status
    );

    let bad_hash = request(
        server.addr,
        format!(
            "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nX-Delete-Hash: abcd\r\nConnection: close\r\n\r\nx"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(bad_hash.status, 400);

    let missing_hash = request(
        server.addr,
        format!(
            "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(missing_hash.status, 400);

    let too_large = request(
        server.addr,
        format!(
            "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nContent-Length: 217089\r\nX-Delete-Hash: {}\r\nConnection: close\r\n\r\n",
            delete_hash(&token)
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(too_large.status, 413);

    let exact_max = vec![7u8; 217_088];
    let max_id = test_id(4);
    assert_eq!(
        put(server.addr, &max_id, &token, &exact_max).await.status,
        201
    );
    let got_max = get(server.addr, &max_id, None).await;
    assert_eq!(got_max.status, 200);
    assert_eq!(got_max.body.len(), 217_088);
    assert_eq!(delete(server.addr, &max_id, Some(&token)).await.status, 204);

    // Empty object is refused.
    let empty_id = test_id(5);
    assert_eq!(put(server.addr, &empty_id, &token, b"").await.status, 400);
    assert_eq!(get(server.addr, &empty_id, None).await.status, 404);

    // Content-Length mismatch: fewer bytes sent must not publish anything.
    let short_id = test_id(6);
    let mut stream = connect(server.addr).await;
    let headers = format!(
        "PUT /v1/o/{short_id} HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\nX-Delete-Hash: {}\r\nConnection: close\r\n\r\n",
        delete_hash(&token)
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    stream.write_all(b"12345").await.unwrap();
    let _ = stream.shutdown().await;
    let mut temp = [0u8; 1024];
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut temp)).await;
    assert_eq!(get(server.addr, &short_id, None).await.status, 404);
    let leftovers: Vec<_> = std::fs::read_dir(&server.dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "temp file left after failed upload");

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn range_edges_over_socket() {
    let server = TestServer::start(|_| {}, None).await;
    let id = test_id(10);
    let token = test_token(10);
    assert_eq!(
        put(server.addr, &id, &token, b"0123456789").await.status,
        201
    );

    let full = get(server.addr, &id, None).await;
    assert_eq!(
        (full.status, full.body.as_slice()),
        (200, &b"0123456789"[..])
    );

    let cases: &[(&str, (u64, u64), &[u8])] = &[
        ("bytes=0-0", (0, 0), b"0"),
        ("bytes=3-5", (3, 5), b"345"),
        ("bytes=0-9", (0, 9), b"0123456789"),
        ("bytes=5-99", (5, 9), b"56789"),
        ("bytes=5-", (5, 9), b"56789"),
        ("bytes=-3", (7, 9), b"789"),
        ("bytes=-99", (0, 9), b"0123456789"),
        ("bytes=9-9", (9, 9), b"9"),
    ];
    for (range, (start, end), body) in cases {
        let response = get(server.addr, &id, Some(range)).await;
        assert_eq!(response.status, 206, "range {range}");
        assert_eq!(response.body.as_slice(), *body, "range {range}");
        assert_eq!(
            response.header("content-range"),
            Some(format!("bytes {start}-{end}/10").as_str()),
            "range {range}"
        );
        assert_eq!(
            response.header("content-length"),
            Some(body.len().to_string().as_str()),
            "range {range}"
        );
    }
    for bad in [
        "bytes=10-10",
        "bytes=10-",
        "bytes=5-4",
        "bytes=-0",
        "bytes=0-1,3-4",
        "items=0-1",
        "bytes=a-b",
        "bytes=",
        "bytes=0-1-2",
    ] {
        let response = get(server.addr, &id, Some(bad)).await;
        assert_eq!(response.status, 416, "bad range {bad}");
        assert!(response.body.is_empty());
        assert_eq!(response.header("content-range"), Some("bytes */10"));
    }
    let two_headers = request(
        server.addr,
        format!(
            "GET /v1/o/{id} HTTP/1.1\r\nHost: x\r\nRange: bytes=0-1\r\nRange: bytes=3-4\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(two_headers.status, 416);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_with_simulated_time_and_sweep() {
    let start = 1_700_000_000u64;
    let server = TestServer::start(|_| {}, Some(start)).await;
    let id = test_id(20);
    let id2 = test_id(21);
    let token = test_token(20);
    assert_eq!(put(server.addr, &id, &token, b"secret").await.status, 201);
    assert_eq!(put(server.addr, &id2, &token, b"second").await.status, 201);

    server.store.clock().set_manual(start + 7 * DAY - 1);
    assert_eq!(get(server.addr, &id, None).await.status, 200);

    server.store.clock().set_manual(start + 7 * DAY);
    assert_eq!(get(server.addr, &id, None).await.status, 404);
    // Not served, but the periodic sweep has not removed the file yet.
    assert!(server.dir.join(&id).is_file());
    // DELETE on an expired object answers 204 whether or not a token is given.
    assert_eq!(delete(server.addr, &id, None).await.status, 204);

    server.store.clock().advance_manual(1);
    assert_eq!(get(server.addr, &id2, None).await.status, 404);
    let removed = server.store.sweep().await;
    assert_eq!(removed, 2);
    assert!(!server.dir.join(&id).exists());
    assert!(!server.dir.join(&id2).exists());
    let objects: Vec<_> = std::fs::read_dir(&server.dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n != ".clock" && n != "uploads-off"
        })
        .collect();
    assert!(objects.is_empty(), "sweep left files: {objects:?}");

    // An id can be uploaded again after expiry.
    server.store.clock().set_manual(start + 20 * DAY);
    assert_eq!(put(server.addr, &id, &token, b"again").await.status, 201);
    assert_eq!(get(server.addr, &id, None).await.body, b"again");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_clock_at_start_keeps_objects() {
    let dir = unique_dir();
    let start = 1_700_000_000u64;
    let id = test_id(30);
    let token = test_token(30);

    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start), false).await;
    assert_eq!(put(server.addr, &id, &token, b"kept").await.status, 201);
    server.stop().await;

    // A clock more than 30 days ahead at start must not delete everything.
    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start + 31 * DAY), false).await;
    assert_eq!(get(server.addr, &id, None).await.status, 200);
    assert_eq!(get(server.addr, &id, None).await.body, b"kept");
    server.stop().await;

    // A clock far behind at start must not expire or delete it either.
    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start - 10_000), false).await;
    assert_eq!(get(server.addr, &id, None).await.status, 200);
    server.stop().await;

    // An outage of more than a day (within 30 days) is trusted and objects expire on time.
    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start + 10 * DAY), false).await;
    assert_eq!(get(server.addr, &id, None).await.status, 404);
    server.stop().await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_keeps_objects_and_tokens() {
    let dir = unique_dir();
    let start = 1_700_000_000u64;
    let id = test_id(40);
    let token = test_token(40);

    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start), false).await;
    assert_eq!(
        put(server.addr, &id, &token, b"restart-body").await.status,
        201
    );
    server.stop().await;

    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start), false).await;
    let got = get(server.addr, &id, None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body, b"restart-body");
    let part = get(server.addr, &id, Some("bytes=8-11")).await;
    assert_eq!(part.status, 206);
    assert_eq!(part.body, b"body");
    assert_eq!(
        delete(server.addr, &id, Some(&test_token(41))).await.status,
        403
    );
    assert_eq!(delete(server.addr, &id, Some(&token)).await.status, 204);
    assert_eq!(get(server.addr, &id, None).await.status, 404);
    server.stop().await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_leftovers_are_swept_at_start() {
    let dir = unique_dir();
    let start = 1_700_000_000u64;
    let id = test_id(50);
    let token = test_token(50);

    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start), false).await;
    assert_eq!(put(server.addr, &id, &token, b"survived").await.status, 201);
    server.stop().await;

    // Simulate a crash during a write: temp files and incomplete/corrupt object names.
    std::fs::write(dir.join(".tmp-crash-1"), b"half written").unwrap();
    std::fs::write(dir.join(".tmp-crash-2"), b"more leftovers").unwrap();
    std::fs::write(dir.join(test_id(51)), b"short").unwrap();
    std::fs::write(dir.join(test_id(52)), b"BADMAGIC00000000................").unwrap();
    std::fs::write(dir.join(test_id(53)), vec![0u8; 48]).unwrap();

    let server = TestServer::start_in(dir.clone(), |_| {}, Some(start), false).await;
    assert!(!dir.join(".tmp-crash-1").exists());
    assert!(!dir.join(".tmp-crash-2").exists());
    assert!(!dir.join(test_id(51)).exists());
    assert!(!dir.join(test_id(52)).exists());
    assert!(!dir.join(test_id(53)).exists());
    assert_eq!(get(server.addr, &test_id(51), None).await.status, 404);
    let got = get(server.addr, &id, None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body, b"survived");
    server.stop().await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn total_limit_under_parallel_uploads() {
    let server = TestServer::start(
        |config| {
            config.total_bytes = 2 * MIN_OBJECT_CHARGE;
            config.bytes_per_hour = 1_000_000;
            config.per_address_bytes_per_hour = 1_000_000;
        },
        None,
    )
    .await;
    let mut handles = Vec::new();
    for n in 0..10u64 {
        let addr = server.addr;
        handles.push(tokio::spawn(async move {
            let id = test_id(100 + n);
            let token = test_token(100 + n);
            let status = put(addr, &id, &token, &vec![n as u8; 1000]).await.status;
            (status, n)
        }));
    }
    let mut results = Vec::new();
    for handle in handles {
        results.push(handle.await.unwrap());
    }
    assert_eq!(
        results.iter().filter(|(s, _)| *s == 201).count(),
        2,
        "{results:?}"
    );
    assert_eq!(
        results.iter().filter(|(s, _)| *s == 507).count(),
        8,
        "{results:?}"
    );

    let objects: Vec<_> = std::fs::read_dir(&server.dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n != ".clock" && n != "uploads-off"
        })
        .collect();
    assert_eq!(objects.len(), 2);
    assert_eq!(
        put(server.addr, &test_id(200), &test_token(200), b"x")
            .await
            .status,
        507
    );
    // Free one slot, then another upload fits.
    let winner = results.iter().find(|(s, _)| *s == 201).unwrap().1;
    assert_eq!(
        delete(
            server.addr,
            &test_id(100 + winner),
            Some(&test_token(100 + winner))
        )
        .await
        .status,
        204
    );
    assert_eq!(
        put(
            server.addr,
            &test_id(201),
            &test_token(201),
            &vec![9u8; 1000]
        )
        .await
        .status,
        201
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_id_parallel_uploads_exactly_one_wins() {
    let server = TestServer::start(|_| {}, None).await;
    let id = test_id(300);
    let mut handles = Vec::new();
    for n in 0..4u64 {
        let addr = server.addr;
        let id = id.clone();
        handles.push(tokio::spawn(async move {
            let token = test_token(300 + n);
            let body = vec![(n + 1) as u8; 65_536];
            (put(addr, &id, &token, &body).await.status, n)
        }));
    }
    let mut results = Vec::new();
    for handle in handles {
        results.push(handle.await.unwrap());
    }
    let winners: Vec<_> = results
        .iter()
        .filter(|(status, _)| *status == 201)
        .collect();
    assert_eq!(winners.len(), 1, "{results:?}");
    assert_eq!(
        results.iter().filter(|(status, _)| *status == 409).count(),
        3,
        "{results:?}"
    );
    let winner = winners[0].1;
    let got = get(server.addr, &id, None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body.len(), 65_536);
    assert!(got.body.iter().all(|b| *b == (winner + 1) as u8));
    // The winning token deletes it; other tokens do not.
    for n in 0..4u64 {
        if n != winner {
            assert_eq!(
                delete(server.addr, &id, Some(&test_token(300 + n)))
                    .await
                    .status,
                403
            );
        }
    }
    assert_eq!(
        delete(server.addr, &id, Some(&test_token(300 + winner)))
            .await
            .status,
        204
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploads_switched_off_without_restart() {
    let server = TestServer::start(|_| {}, None).await;
    let id = test_id(400);
    let token = test_token(400);
    assert_eq!(put(server.addr, &id, &token, b"old").await.status, 201);

    std::fs::write(server.dir.join("uploads-off"), b"").unwrap();
    assert_eq!(
        put(server.addr, &test_id(401), &token, b"new").await.status,
        503
    );
    assert_eq!(get(server.addr, &id, None).await.status, 200);
    assert_eq!(delete(server.addr, &id, Some(&token)).await.status, 204);

    std::fs::remove_file(server.dir.join("uploads-off")).unwrap();
    assert_eq!(
        put(server.addr, &test_id(402), &token, b"new").await.status,
        201
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hourly_and_per_address_limits() {
    // Soft per-address limit from the proxy header on loopback connections.
    let server = TestServer::start(
        |config| {
            config.per_address_bytes_per_hour = MIN_OBJECT_CHARGE;
            config.bytes_per_hour = 1_000_000;
        },
        None,
    )
    .await;
    let token = test_token(500);
    let hash = delete_hash(&token);
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(500),
            &hash,
            "CF-Connecting-IP: 203.0.113.5\r\n",
            &[1u8; 600]
        )
        .await
        .status,
        201
    );
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(501),
            &hash,
            "CF-Connecting-IP: 203.0.113.5\r\n",
            &[1u8; 600]
        )
        .await
        .status,
        429
    );
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(502),
            &hash,
            "CF-Connecting-IP: 203.0.113.6\r\n",
            &[1u8; 600]
        )
        .await
        .status,
        201
    );
    server.stop().await;

    // Global bytes-per-hour for all together.
    let server = TestServer::start(
        |config| {
            config.bytes_per_hour = MIN_OBJECT_CHARGE;
            config.per_address_bytes_per_hour = 1_000_000;
        },
        None,
    )
    .await;
    let token = test_token(510);
    let hash = delete_hash(&token);
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(510),
            &hash,
            "CF-Connecting-IP: 203.0.113.7\r\n",
            &[1u8; 600]
        )
        .await
        .status,
        201
    );
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(511),
            &hash,
            "CF-Connecting-IP: 203.0.113.8\r\n",
            &[1u8; 600]
        )
        .await
        .status,
        429
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disk_free_below_minimum_refuses_upload() {
    let server = TestServer::start(
        |config| {
            config.min_free_bytes = u64::MAX;
        },
        None,
    )
    .await;
    assert_eq!(health(server.addr).await.status, 200);
    assert_eq!(
        put(server.addr, &test_id(600), &test_token(600), b"x")
            .await
            .status,
        507
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_header_client_is_cut_off() {
    let server = TestServer::start(
        |config| {
            config.header_time = Duration::from_secs(1);
        },
        None,
    )
    .await;
    let mut stream = connect(server.addr).await;
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: x\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1400)).await;
    let mut buffer = [0u8; 256];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await;
    match read {
        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => {}
        Ok(Ok(n)) => {
            let text = String::from_utf8_lossy(&buffer[..n]);
            assert!(!text.contains("200 OK"), "slow header got 200: {text}");
        }
    }
    server.stop().await;
}

async fn slow_put_is_not_published(
    server: &TestServer,
    id: &str,
    token: &str,
    content_length: usize,
    chunk: &[u8],
    rounds: usize,
    pause: Duration,
) {
    let mut stream = connect(server.addr).await;
    let headers = format!(
        "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nContent-Length: {content_length}\r\nX-Delete-Hash: {}\r\nConnection: close\r\n\r\n",
        delete_hash(token)
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    for _ in 0..rounds {
        let _ = tokio::time::timeout(Duration::from_millis(100), stream.write_all(chunk)).await;
        tokio::time::sleep(pause).await;
    }
    let mut all = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        match tokio::time::timeout(Duration::from_millis(400), stream.read(&mut buffer)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => {
                all.extend_from_slice(&buffer[..n]);
                if all.len() >= 1024 {
                    break;
                }
            }
        }
    }
    let text = String::from_utf8_lossy(&all);
    assert!(
        !text.contains("201 Created"),
        "slow upload was accepted: {text}"
    );
    assert_eq!(get(server.addr, id, None).await.status, 404);
    let leftovers: Vec<_> = std::fs::read_dir(&server.dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "slow upload left temp files");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_body_idle_is_cut_off() {
    let server = TestServer::start(
        |config| {
            config.idle_time = Duration::from_secs(1);
            config.body_time = Duration::from_secs(5);
            config.min_speed_bytes_per_sec = 1;
        },
        None,
    )
    .await;
    slow_put_is_not_published(
        &server,
        &test_id(700),
        &test_token(700),
        100,
        b"0123456789",
        1,
        Duration::from_millis(1400),
    )
    .await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_body_minimum_speed_is_cut_off() {
    let server = TestServer::start(
        |config| {
            config.idle_time = Duration::from_secs(4);
            config.body_time = Duration::from_secs(6);
            config.min_speed_bytes_per_sec = 10_000;
        },
        None,
    )
    .await;
    slow_put_is_not_published(
        &server,
        &test_id(701),
        &test_token(701),
        10_000,
        &[1u8; 30],
        6,
        Duration::from_millis(350),
    )
    .await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_connections_total_and_per_address() {
    // Total connection limit returns 503 while a slow connection holds the only slot.
    let server = TestServer::start(
        |config| {
            config.max_connections = 1;
            config.header_time = Duration::from_secs(2);
        },
        None,
    )
    .await;
    let mut slow = connect(server.addr).await;
    slow.write_all(b"GET /v1/health HTTP/1.1\r\nHost: x\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let response = health(server.addr).await;
    assert_eq!(response.status, 503);
    drop(slow);
    tokio::time::sleep(Duration::from_millis(150)).await;
    server.stop().await;

    // Per-address connection limit: one slow upload holds the guard for its address.
    let server = TestServer::start(
        |config| {
            config.max_connections = 10;
            config.max_connections_per_address = 1;
            config.body_time = Duration::from_secs(5);
            config.idle_time = Duration::from_secs(5);
        },
        None,
    )
    .await;
    let id = test_id(800);
    let token = test_token(800);
    let mut slow = connect(server.addr).await;
    let headers = format!(
        "PUT /v1/o/{id} HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\nX-Delete-Hash: {}\r\nCF-Connecting-IP: 203.0.113.5\r\n\r\n",
        delete_hash(&token)
    );
    slow.write_all(headers.as_bytes()).await.unwrap();
    slow.write_all(b"x").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let same = request(
        server.addr,
        b"GET /v1/health HTTP/1.1\r\nHost: x\r\nCF-Connecting-IP: 203.0.113.5\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(same.status, 429);
    assert_eq!(health(server.addr).await.status, 200);
    drop(slow);
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hourly_line_has_counts_and_no_sensitive_data() {
    let server = TestServer::start(|_| {}, None).await;
    let id = test_id(900);
    let token = test_token(900);
    assert_eq!(put(server.addr, &id, &token, b"hello").await.status, 201);
    assert_eq!(get(server.addr, &id, Some("bytes=1-3")).await.status, 206);
    assert_eq!(delete(server.addr, &id, Some(&token)).await.status, 204);
    assert_eq!(health(server.addr).await.status, 200);
    let line = server.store.hourly_line();
    assert!(line.contains("requests=4"), "{line}");
    assert!(line.contains("get=1"), "{line}");
    assert!(line.contains("put=1"), "{line}");
    assert!(line.contains("delete=1"), "{line}");
    assert!(line.contains("health=1"), "{line}");
    assert!(line.contains("uploaded_bytes=5"), "{line}");
    assert!(line.contains("downloaded_bytes=3"), "{line}");
    assert!(!line.contains(&id), "{line}");
    assert!(!line.contains(&token), "{line}");
    assert!(!line.contains("127.0.0.1"), "{line}");
    assert!(!line.contains("203.0.113"), "{line}");
    let second = server.store.hourly_line();
    assert!(second.contains("requests=0"), "{second}");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_control_no_store_on_200_206_404() {
    let server = TestServer::start(|_| {}, None).await;
    let id = test_id(1100);
    let token = test_token(1100);
    let created = put(server.addr, &id, &token, b"0123456789").await;
    assert_eq!(created.status, 201);
    assert_eq!(created.header("cache-control"), Some("no-store"));
    let full = get(server.addr, &id, None).await;
    assert_eq!(full.status, 200);
    assert_eq!(full.header("cache-control"), Some("no-store"));
    let part = get(server.addr, &id, Some("bytes=2-4")).await;
    assert_eq!(part.status, 206);
    assert_eq!(part.header("cache-control"), Some("no-store"));
    let missing = get(server.addr, &test_id(1101), None).await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.header("cache-control"), Some("no-store"));
    let health_response = health(server.addr).await;
    assert_eq!(health_response.status, 200);
    assert_eq!(health_response.header("cache-control"), Some("no-store"));
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tiny_uploads_charge_minimum_and_accounting() {
    let charge = MIN_OBJECT_CHARGE;
    let start = 1_700_000_000u64;
    let dir = unique_dir();
    let token = test_token(1000);
    let server = TestServer::start_in(
        dir.clone(),
        |config| {
            config.total_bytes = 3 * charge;
            config.bytes_per_hour = 1_000_000;
            config.per_address_bytes_per_hour = 1_000_000;
        },
        Some(start),
        false,
    )
    .await;
    for n in 0..3 {
        let id = test_id(1000 + n);
        assert_eq!(put(server.addr, &id, &token, b"x").await.status, 201);
        let got = get(server.addr, &id, None).await;
        assert_eq!(got.status, 200);
        assert_eq!(got.body.len(), 1);
    }
    let fourth = test_id(1004);
    assert_eq!(put(server.addr, &fourth, &token, b"x").await.status, 507);
    assert_eq!(
        delete(server.addr, &test_id(1000), Some(&token))
            .await
            .status,
        204
    );
    assert_eq!(put(server.addr, &fourth, &token, b"x").await.status, 201);
    for n in [1001, 1002, 1004] {
        assert_eq!(
            delete(server.addr, &test_id(n), Some(&token)).await.status,
            204
        );
    }
    let line = server.store.hourly_line();
    assert!(line.contains("objects=0 stored_bytes=0"), "{line}");

    assert_eq!(
        put(server.addr, &test_id(1010), &token, b"a").await.status,
        201
    );
    assert_eq!(
        put(server.addr, &test_id(1011), &token, b"b").await.status,
        201
    );
    server.stop().await;

    // Restart keeps the same charged accounting.
    let server = TestServer::start_in(
        dir.clone(),
        |config| {
            config.total_bytes = 3 * charge;
            config.bytes_per_hour = 1_000_000;
            config.per_address_bytes_per_hour = 1_000_000;
        },
        Some(start),
        false,
    )
    .await;
    let line = server.store.hourly_line();
    assert!(
        line.contains(&format!("objects=2 stored_bytes={}", 2 * charge)),
        "{line}"
    );
    assert_eq!(
        put(server.addr, &test_id(1012), &token, b"c").await.status,
        201
    );
    assert_eq!(
        put(server.addr, &test_id(1013), &token, b"d").await.status,
        507
    );

    // Expiry sweep returns accounting to zero and frees room.
    server.store.clock().set_manual(start + 7 * DAY + 1);
    assert_eq!(server.store.sweep().await, 3);
    let line = server.store.hourly_line();
    assert!(line.contains("objects=0 stored_bytes=0"), "{line}");
    assert_eq!(
        put(server.addr, &test_id(1014), &token, b"e").await.status,
        201
    );
    server.stop().await;
    let _ = std::fs::remove_dir_all(&dir);

    // An aborted upload releases its reservation and accounting.
    let server = TestServer::start(
        |config| {
            config.total_bytes = charge;
            config.bytes_per_hour = 1_000_000;
            config.per_address_bytes_per_hour = 1_000_000;
        },
        None,
    )
    .await;
    let slow_token = test_token(1020);
    let slow_hash = delete_hash(&slow_token);
    let mut stream = connect(server.addr).await;
    let headers = format!(
        "PUT /v1/o/{} HTTP/1.1\r\nHost: x\r\nContent-Length: 1000\r\nX-Delete-Hash: {slow_hash}\r\n\r\n",
        test_id(1020)
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    stream.write_all(b"partial").await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        put(server.addr, &test_id(1021), &slow_token, b"x")
            .await
            .status,
        507
    );
    drop(stream);
    let mut released = false;
    for _ in 0..40 {
        let status = put(server.addr, &test_id(1021), &slow_token, b"x")
            .await
            .status;
        if status == 201 {
            released = true;
            break;
        }
        assert_eq!(status, 507);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(released, "aborted reservation was not released");
    assert_eq!(
        delete(server.addr, &test_id(1021), Some(&slow_token))
            .await
            .status,
        204
    );
    let line = server.store.hourly_line();
    assert!(line.contains("objects=0 stored_bytes=0"), "{line}");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tiny_uploads_reach_hourly_and_address_limits() {
    let charge = MIN_OBJECT_CHARGE;
    let token = test_token(1030);
    let hash = delete_hash(&token);

    let server = TestServer::start(
        |config| {
            config.bytes_per_hour = 2 * charge;
            config.per_address_bytes_per_hour = 1_000_000;
        },
        None,
    )
    .await;
    for n in 0..2 {
        assert_eq!(
            put_headers(
                server.addr,
                &test_id(1030 + n),
                &hash,
                "CF-Connecting-IP: 203.0.113.10\r\n",
                b"x"
            )
            .await
            .status,
            201
        );
    }
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1032),
            &hash,
            "CF-Connecting-IP: 203.0.113.11\r\n",
            b"x"
        )
        .await
        .status,
        429
    );
    server.stop().await;

    let server = TestServer::start(
        |config| {
            config.per_address_bytes_per_hour = 2 * charge;
            config.bytes_per_hour = 1_000_000;
        },
        None,
    )
    .await;
    for n in 0..2 {
        assert_eq!(
            put_headers(
                server.addr,
                &test_id(1040 + n),
                &hash,
                "CF-Connecting-IP: 203.0.113.10\r\n",
                b"x"
            )
            .await
            .status,
            201
        );
    }
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1042),
            &hash,
            "CF-Connecting-IP: 203.0.113.10\r\n",
            b"x"
        )
        .await
        .status,
        429
    );
    // IPv4-mapped IPv6 shares the IPv4 address key.
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1043),
            &hash,
            "CF-Connecting-IP: ::ffff:203.0.113.10\r\n",
            b"x"
        )
        .await
        .status,
        429
    );
    // IPv6 addresses in one /64 share the per-address allowance (two objects here).
    for n in [1044, 1045] {
        let header = if n == 1044 {
            "CF-Connecting-IP: 2001:db8:5:6::1\r\n"
        } else {
            "CF-Connecting-IP: 2001:db8:5:6:ffff::2\r\n"
        };
        assert_eq!(
            put_headers(server.addr, &test_id(n), &hash, header, b"x")
                .await
                .status,
            201
        );
    }
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1049),
            &hash,
            "CF-Connecting-IP: 2001:db8:5:6:1:2:3:4\r\n",
            b"x"
        )
        .await
        .status,
        429
    );
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1046),
            &hash,
            "CF-Connecting-IP: 2001:db8:5:7::1\r\n",
            b"x"
        )
        .await
        .status,
        201
    );
    // Unparseable headers share one fallback key (two objects here, then refused).
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1047),
            &hash,
            "CF-Connecting-IP: garbage\r\n",
            b"x"
        )
        .await
        .status,
        201
    );
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1048),
            &hash,
            "CF-Connecting-IP: other-garbage\r\n",
            b"x"
        )
        .await
        .status,
        201
    );
    assert_eq!(
        put_headers(
            server.addr,
            &test_id(1050),
            &hash,
            "CF-Connecting-IP: yet-another\r\n",
            b"x"
        )
        .await
        .status,
        429
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn binary_check_config_and_clean_sigterm() {
    let base = unique_dir();
    let config_path = base.join("store.conf");
    let data_dir = base.join("data");
    let config_text = format!(
        "listen = 127.0.0.1:0\ndata = {}\ntotal_bytes = 10 MB\nmin_free_bytes = 0\n",
        data_dir.display()
    );
    std::fs::write(&config_path, config_text).unwrap();
    let binary = env!("CARGO_BIN_EXE_pathweft-store");

    let output = std::process::Command::new(binary)
        .args(["check-config", "--config", config_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("listen=127.0.0.1:8097") || text.contains("listen=127.0.0.1:0"));
    assert!(text.contains("total_bytes=10000000"));

    let bad_path = base.join("bad.conf");
    std::fs::write(&bad_path, "unknown_key = 1\n").unwrap();
    let output = std::process::Command::new(binary)
        .args(["check-config", "--config", bad_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!output.status.success());

    // Start the real binary, then send SIGTERM to the process we started and expect exit 0.
    let child = std::process::Command::new(binary)
        .args(["--config", config_path.to_str().unwrap()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    for _ in 0..60 {
        if data_dir.join(".clock").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let status = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let mut child = child;
    let waited = tokio::task::spawn_blocking(move || child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(waited.success(), "SIGTERM exit status: {waited:?}");
    let _ = std::fs::remove_dir_all(&base);
}
