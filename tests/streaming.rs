//! M3 gate: a large file download streams with bounded memory, also to a slow client.
//! Its own test binary, so no other test shares the process whose memory is measured.

mod common;

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::harness::*;
use rand::{Rng, SeedableRng};
use reqwest::{Method, StatusCode};
use sha2::{Digest, Sha256};

const FILE_MIB: usize = 256;
/// Growth allowed while streaming. Measured growth is flat at ~70 MiB for 64–384 MiB files
/// (Rustic's 32 MiB blob cache, whole-blob reads, the download queue, allocator slack); the
/// bound only has to show the file is never buffered.
const MAX_GROWTH_MIB: u64 = FILE_MIB as u64 / 2;

fn rss_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .unwrap()
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .unwrap();
    kib * 1024
}

#[tokio::test(flavor = "multi_thread")]
async fn large_download_streams_with_bounded_memory() {
    let h = Harness::start().await;
    let repo = h.create_repo("nas").await;
    h.init_repository(&repo).await;
    let data = h.path("data/big");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("big.bin");
    let mut expected = Sha256::new();
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&file).unwrap());
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        let mut buf = vec![0u8; 1 << 20];
        for _ in 0..FILE_MIB {
            rng.fill(&mut buf[..]);
            expected.update(&buf);
            f.write_all(&buf).unwrap();
        }
    }
    let file = std::fs::canonicalize(&file).unwrap();
    let (_, run) = h.back_up("big", &data, &[&repo]).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let snapshot = run["destinations"][0]["snapshot_id"].as_str().unwrap();
    let base = format!("/api/v1/repositories/{repo}/snapshots/{snapshot}");
    // Load the repository handle (index) before measuring.
    let (s, _) = h.get(&format!("{base}/tree")).await;
    assert_eq!(s, StatusCode::OK);

    let baseline = rss_bytes();
    let peak = Arc::new(AtomicU64::new(baseline));
    let sampler = {
        let peak = peak.clone();
        tokio::spawn(async move {
            loop {
                peak.fetch_max(rss_bytes(), Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    };
    let path = format!(
        "{base}/file?path={}",
        file.to_str().unwrap().replace('/', "%2F")
    );
    let mut res = h.req(Method::GET, &path).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.content_length(),
        Some((FILE_MIB as u64) << 20),
        "length known up front"
    );
    let mut got = Sha256::new();
    let (mut n, mut since_pause) = (0usize, 0usize);
    while let Some(chunk) = res.chunk().await.unwrap() {
        got.update(&chunk);
        n += chunk.len();
        since_pause += chunk.len();
        // A slow client: the server must wait, not buffer.
        if since_pause >= 4 << 20 {
            since_pause = 0;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
    sampler.abort();
    assert_eq!(n, FILE_MIB << 20);
    assert_eq!(got.finalize(), expected.finalize(), "byte exact");
    let growth = peak.load(Ordering::Relaxed).saturating_sub(baseline) >> 20;
    eprintln!("download of {FILE_MIB} MiB: peak RSS growth {growth} MiB");
    assert!(
        growth < MAX_GROWTH_MIB,
        "RSS grew by {growth} MiB while streaming a {FILE_MIB} MiB file"
    );
}
