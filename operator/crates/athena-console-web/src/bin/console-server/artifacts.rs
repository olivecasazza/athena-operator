//! Only advertise figure URLs that resolve.
//!
//! The figures URL is derived from status (`figuresUri` under `/workspace/`
//! maps to Panathenaia's filmstrip route), but most runs never write a
//! filmstrip: the browser then shows "could not be loaded" for evidence that
//! was never produced. Each URL is checked with a HEAD request before it is
//! published. A found artifact stays cached for the process lifetime (figures
//! are not deleted); a missing one is re-checked after [`MISSING_TTL`], since a
//! running experiment may write it later. Network errors are not cached.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use athena_console_web::models::ResourceSummary;
use parking_lot::Mutex;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

const MISSING_TTL: Duration = Duration::from_secs(600);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const CONCURRENCY: usize = 16;

#[derive(Clone, Copy)]
enum Seen {
    Found,
    Missing(Instant),
}

static CACHE: LazyLock<Mutex<HashMap<String, Seen>>> = LazyLock::new(Default::default);

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .build()
        .expect("reqwest client")
});

fn cache() -> &'static Mutex<HashMap<String, Seen>> {
    &CACHE
}

/// `Some(true/false)` when the cache answers, `None` when it must be probed.
fn cached(url: &str, now: Instant) -> Option<bool> {
    match cache().lock().get(url)? {
        Seen::Found => Some(true),
        Seen::Missing(at) if now.duration_since(*at) < MISSING_TTL => Some(false),
        Seen::Missing(_) => None,
    }
}

async fn probe(url: String) -> (String, Option<bool>) {
    let found = match CLIENT.head(&url).send().await {
        Ok(response) if response.status().is_success() => Some(true),
        Ok(response) if response.status().is_client_error() => Some(false),
        // 5xx or transport error: the artifact's existence is unknown.
        _ => None,
    };
    (url, found)
}

/// Drop each experiment's `figures_url` that does not resolve.
pub async fn keep_resolvable_figures(experiments: &mut [ResourceSummary]) {
    let now = Instant::now();
    let mut pending: Vec<String> = experiments
        .iter()
        .filter_map(|e| e.figures_url.clone())
        .filter(|url| cached(url, now).is_none())
        .collect();
    pending.sort();
    pending.dedup();

    let gate = Arc::new(Semaphore::new(CONCURRENCY));
    let mut probes = JoinSet::new();
    for url in pending {
        let gate = gate.clone();
        probes.spawn(async move {
            let _permit = gate.acquire_owned().await.expect("semaphore open");
            probe(url).await
        });
    }
    let mut unknown = Vec::new();
    while let Some(Ok((url, found))) = probes.join_next().await {
        match found {
            Some(true) => {
                cache().lock().insert(url, Seen::Found);
            }
            Some(false) => {
                cache().lock().insert(url, Seen::Missing(now));
            }
            None => unknown.push(url),
        }
    }
    for e in experiments.iter_mut() {
        let keep = e.figures_url.as_deref().is_some_and(|url| {
            cached(url, now) == Some(true) || unknown.iter().any(|u| u == url)
        });
        if !keep {
            e.figures_url = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// One-shot HTTP server answering every request with `status`.
    async fn serve(status: u16) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let reply = format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    fn exp(url: Option<String>) -> ResourceSummary {
        ResourceSummary { figures_url: url, ..Default::default() }
    }

    #[rstest]
    #[case::found_is_kept(200, true)]
    #[case::missing_is_dropped(404, false)]
    #[case::forbidden_is_dropped(403, false)]
    #[case::server_error_is_unknown_and_kept(503, true)]
    #[tokio::test]
    async fn figures_are_published_only_when_they_may_exist(#[case] status: u16, #[case] kept: bool) {
        let url = format!("{}/figures/{status}.png", serve(status).await);
        let mut experiments = vec![exp(Some(url.clone())), exp(None)];
        keep_resolvable_figures(&mut experiments).await;
        assert_eq!(experiments[0].figures_url.is_some(), kept);
        assert_eq!(experiments[1].figures_url, None);
    }

    #[tokio::test]
    async fn unreachable_host_is_unknown_not_missing() {
        // Bind then drop: the port refuses connections.
        let addr = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let url = format!("http://{addr}/figures/x.png");
        let mut experiments = vec![exp(Some(url.clone()))];
        keep_resolvable_figures(&mut experiments).await;
        assert_eq!(experiments[0].figures_url.as_deref(), Some(url.as_str()));
        assert!(cached(&url, Instant::now()).is_none(), "errors are not cached");
    }

    #[rstest]
    #[case::fresh_missing_is_answered(Duration::from_secs(1), Some(false))]
    #[case::stale_missing_is_reprobed(MISSING_TTL + Duration::from_secs(1), None)]
    fn missing_expires(#[case] age: Duration, #[case] expected: Option<bool>) {
        let url = format!("http://cache.test/{}", age.as_secs());
        let now = Instant::now();
        cache().lock().insert(url.clone(), Seen::Missing(now));
        assert_eq!(cached(&url, now + age), expected);
    }
}
