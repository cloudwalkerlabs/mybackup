//! HTTP Basic authentication (fixed user `admin`), failure rate limiting and CSRF checks
//! (PLAN.md §9).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::api::error::ApiError;
use crate::server::AppState;

pub const USERNAME: &str = "admin";
/// Header every state-changing request must carry (any non-empty value). Browsers cannot
/// add it cross-origin without a CORS preflight, which this server never approves.
pub const CSRF_HEADER: &str = "x-requested-by";

const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const MAX_FAILURES_PER_IP: u32 = 10;
const MAX_FAILURES_GLOBAL: u32 = 100;
const MAX_TRACKED_IPS: usize = 4096;

/// Authentication mode with the admin password held only as a SHA-256 digest.
pub enum Authenticator {
    Basic {
        digest: [u8; 32],
        limiter: FailureLimiter,
    },
    Insecure,
}

impl Authenticator {
    pub fn basic(password: &str) -> Self {
        Self::Basic {
            digest: Sha256::digest(password.as_bytes()).into(),
            limiter: FailureLimiter::default(),
        }
    }

    fn check(&self, headers: &HeaderMap) -> bool {
        let Self::Basic { digest, .. } = self else {
            return true;
        };
        let Some(creds) = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                let (scheme, rest) = v.split_once(' ')?;
                scheme.eq_ignore_ascii_case("basic").then_some(rest.trim())
            })
            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
            .and_then(|raw| String::from_utf8(raw).ok())
        else {
            return false;
        };
        let Some((user, pass)) = creds.split_once(':') else {
            return false;
        };
        let given: [u8; 32] = Sha256::digest(pass.as_bytes()).into();
        // Evaluate both comparisons to keep timing independent of which one failed.
        let user_ok = user.as_bytes().ct_eq(USERNAME.as_bytes());
        let pass_ok = given.ct_eq(digest);
        (user_ok & pass_ok).into()
    }
}

/// Counts failed logins per client IP and globally in a fixed window; once over the limit
/// further attempts are refused without checking credentials.
#[derive(Default)]
pub struct FailureLimiter {
    inner: Mutex<LimiterState>,
}

#[derive(Default)]
struct LimiterState {
    per_ip: HashMap<IpAddr, (Instant, u32)>,
    global: Option<(Instant, u32)>,
}

impl FailureLimiter {
    /// Seconds until attempts are allowed again, if currently limited.
    fn blocked_for(&self, ip: IpAddr) -> Option<u64> {
        let now = Instant::now();
        let st = self.inner.lock().expect("limiter lock");
        let over = |e: Option<&(Instant, u32)>, max| {
            e.filter(|(start, n)| *n >= max && now.duration_since(*start) < FAILURE_WINDOW)
                .map(|(start, _)| (FAILURE_WINDOW - now.duration_since(*start)).as_secs() + 1)
        };
        over(st.per_ip.get(&ip), MAX_FAILURES_PER_IP)
            .or_else(|| over(st.global.as_ref(), MAX_FAILURES_GLOBAL))
    }

    fn record_failure(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut st = self.inner.lock().expect("limiter lock");
        let bump = |e: &mut (Instant, u32)| {
            if now.duration_since(e.0) >= FAILURE_WINDOW {
                *e = (now, 0);
            }
            e.1 += 1;
        };
        if st.per_ip.len() >= MAX_TRACKED_IPS && !st.per_ip.contains_key(&ip) {
            st.per_ip
                .retain(|_, (start, _)| now.duration_since(*start) < FAILURE_WINDOW);
            if st.per_ip.len() >= MAX_TRACKED_IPS {
                // Still full of active offenders: rely on the global limit.
                st.per_ip.clear();
            }
        }
        bump(st.per_ip.entry(ip).or_insert((now, 0)));
        bump(st.global.get_or_insert((now, 0)));
    }
}

fn client_ip(req: &Request) -> IpAddr {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0.ip())
}

/// Authentication middleware for every route except the opt-in public liveness probe.
pub async fn require_auth(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if state.settings().public_liveness && req.uri().path() == "/health/live" {
        return next.run(req).await;
    }
    let auth = state.authenticator();
    let Authenticator::Basic { limiter, .. } = auth else {
        return next.run(req).await;
    };
    let ip = client_ip(&req);
    if let Some(secs) = limiter.blocked_for(ip) {
        return ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_failed_logins",
            "too many failed login attempts; try again later",
        )
        .with_header(header::RETRY_AFTER, &secs.to_string())
        .into_response();
    }
    if auth.check(req.headers()) {
        return next.run(req).await;
    }
    if req.headers().contains_key(header::AUTHORIZATION) {
        limiter.record_failure(ip);
        tracing::warn!(%ip, path = req.uri().path(), "failed login");
    }
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "authentication required",
    )
    .with_header(
        header::WWW_AUTHENTICATE,
        "Basic realm=\"backup-manager\", charset=\"UTF-8\"",
    )
    .into_response()
}

/// CSRF protection for state-changing requests, in every auth mode: same-origin only,
/// custom header required, form/plain-text bodies refused.
pub async fn csrf(req: Request, next: Next) -> Response {
    if matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        return next.run(req).await;
    }
    match csrf_check(req.headers()) {
        Ok(()) => next.run(req).await,
        Err(e) => e.into_response(),
    }
}

fn csrf_check(h: &HeaderMap) -> Result<(), ApiError> {
    let reject = |detail: &str| ApiError::new(StatusCode::FORBIDDEN, "csrf_rejected", detail);
    if h.get("sec-fetch-site")
        .is_some_and(|v| v.as_bytes() == b"cross-site" || v.as_bytes() == b"same-site")
    {
        return Err(reject("cross-site request refused"));
    }
    if let Some(origin) = h.get(header::ORIGIN) {
        let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
        let origin_host = origin
            .to_str()
            .ok()
            .and_then(|o| o.split_once("://"))
            .map(|(_, rest)| rest);
        if origin_host.is_none() || origin_host != host {
            return Err(reject("cross-origin request refused"));
        }
    }
    if h.get(CSRF_HEADER).is_none_or(|v| v.is_empty()) {
        return Err(reject("missing X-Requested-By header"));
    }
    if let Some(ct) = h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
        let mime = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if matches!(
            mime.as_str(),
            "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
        ) {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "request bodies must be application/json",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn basic(user: &str, pass: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        let v = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        h.insert(header::AUTHORIZATION, format!("Basic {v}").parse().unwrap());
        h
    }

    #[test]
    fn basic_auth_checks_user_and_password() {
        let a = Authenticator::basic("pw:with:colons");
        assert!(a.check(&basic("admin", "pw:with:colons")));
        assert!(!a.check(&basic("root", "pw:with:colons")));
        assert!(!a.check(&basic("admin", "pw")));
        assert!(!a.check(&HeaderMap::new()));
        assert!(Authenticator::Insecure.check(&HeaderMap::new()));
    }

    #[test]
    fn limiter_blocks_after_repeated_failures() {
        let l = FailureLimiter::default();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        for _ in 0..MAX_FAILURES_PER_IP {
            assert!(l.blocked_for(ip).is_none());
            l.record_failure(ip);
        }
        assert!(l.blocked_for(ip).is_some_and(|s| s <= 61));
        assert!(l.blocked_for("192.0.2.2".parse().unwrap()).is_none());
    }

    #[test]
    fn csrf_rules() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "localhost:8080".parse().unwrap());
        assert_eq!(csrf_check(&h).unwrap_err().code, "csrf_rejected");
        h.insert(CSRF_HEADER, "cli".parse().unwrap());
        assert!(csrf_check(&h).is_ok());
        h.insert(header::ORIGIN, "http://localhost:8080".parse().unwrap());
        assert!(csrf_check(&h).is_ok());
        h.insert(header::ORIGIN, "http://evil.example".parse().unwrap());
        assert!(csrf_check(&h).is_err());
        h.remove(header::ORIGIN);
        h.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        assert_eq!(csrf_check(&h).unwrap_err().code, "unsupported_media_type");
    }
}
