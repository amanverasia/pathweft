mod common;

use std::time::{Duration, Instant};

use common::*;

/// Load check (at most one minute): 200 parallel uploads and 200 parallel downloads.
/// Run with: cargo test -p pathweft-store --test load -- --ignored --nocapture
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn load_200_parallel_uploads_and_downloads() {
    let server = TestServer::start(
        |config| {
            config.max_connections = 512;
            config.max_connections_per_address = 512;
            config.total_bytes = 200_000_000;
            config.bytes_per_hour = 1_000_000_000;
            config.per_address_bytes_per_hour = 1_000_000_000;
            config.header_time = Duration::from_secs(10);
            config.body_time = Duration::from_secs(30);
            config.idle_time = Duration::from_secs(10);
        },
        None,
    )
    .await;

    let count = 200u64;
    let body = vec![0x5au8; 217_088];
    let start = Instant::now();

    let mut uploads = Vec::new();
    for n in 0..count {
        let addr = server.addr;
        let body = body.clone();
        uploads.push(tokio::spawn(async move {
            let id = test_id(10_000 + n);
            let token = test_token(10_000 + n);
            let response = put(addr, &id, &token, &body).await;
            (response.status, response.body.len())
        }));
    }
    let mut uploaded = 0usize;
    for handle in uploads {
        let (status, _) = handle.await.unwrap();
        assert_eq!(status, 201);
        uploaded += 1;
    }
    let upload_elapsed = start.elapsed();

    let start_downloads = Instant::now();
    let mut downloads = Vec::new();
    for n in 0..count {
        let addr = server.addr;
        downloads.push(tokio::spawn(async move {
            let id = test_id(10_000 + n);
            let response = get(addr, &id, None).await;
            (response.status, response.body.len())
        }));
    }
    let mut downloaded_bytes = 0usize;
    for handle in downloads {
        let (status, len) = handle.await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(len, body.len());
        downloaded_bytes += len;
    }
    let download_elapsed = start_downloads.elapsed();
    let total_elapsed = start.elapsed();
    let (rss_kb, hwm_kb) = memory_kb();
    println!(
        "load: {uploaded} uploads in {:?}, {} downloads ({} bytes) in {:?}, total {:?}; memory: RSS={} kB, HWM={} kB",
        upload_elapsed, count, downloaded_bytes, download_elapsed, total_elapsed, rss_kb, hwm_kb
    );
    assert!(total_elapsed < Duration::from_secs(60));
    server.stop().await;
}

fn memory_kb() -> (u64, u64) {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mut rss = 0;
    let mut hwm = 0;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("VmRSS:") {
            rss = value
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
        if let Some(value) = line.strip_prefix("VmHWM:") {
            hwm = value
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    (rss, hwm)
}
