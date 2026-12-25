//! Per-client request limits on the routes that fan out to ESI or start
//! background work for the caller (module appraisal, asset and contract
//! refreshes, re-estimation), and one of its own on the fitting solver,
//! whose searches load the machine instead. Without them a script posting random ids
//! burns the app's ESI error budget, which throttles every job and the
//! login callback with it. Clients are told apart by the proxy's
//! `X-Forwarded-For` (Caddy sets it); requests without one, such as the
//! test router's, are not counted.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;

use super::AppState;

/// Requests per client per window on the limited routes.
pub const ESI_FANOUT_LIMIT: u32 = 30;

/// Searches per client per window. The damage solver's page searches
/// again with every change, so this allows for two a second, more than
/// anyone keeps up by hand.
pub const SOLVE_LIMIT: u32 = 120;

/// The counting window.
pub const WINDOW: Duration = Duration::from_secs(60);

/// What is counted together: a client's searches do not use up what it
/// may ask of ESI, nor the other way round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Limited {
    EsiFanout,
    Solve,
}

impl Limited {
    /// Requests per client per window.
    fn most(self) -> u32 {
        match self {
            Self::EsiFanout => ESI_FANOUT_LIMIT,
            Self::Solve => SOLVE_LIMIT,
        }
    }
}

/// The limited routes (method, path prefix).
const LIMITED: &[(&str, &str, Limited)] = &[
    ("POST", "/modules", Limited::EsiFanout),
    ("POST", "/api/modules", Limited::EsiFanout),
    ("POST", "/personal/modules", Limited::EsiFanout),
    ("POST", "/personal/contracts", Limited::EsiFanout),
    ("POST", "/estimate/", Limited::EsiFanout),
    ("POST", "/api/fitting/solve", Limited::Solve),
];

/// Laravel's throttle response text.
const TOO_MANY: &str = "Too Many Attempts.";

#[derive(Default)]
pub struct RateLimits {
    windows: Mutex<HashMap<(Limited, String), (Instant, u32)>>,
}

impl RateLimits {
    /// Counts one request for the client; false once the window is full.
    pub fn allow(&self, limited: Limited, client: &str, now: Instant) -> bool {
        let mut windows = self.windows.lock().expect("rate limit lock");
        // Forgotten clients fall out on the next pass so the map stays
        // proportional to the active set.
        windows.retain(|_, (started, _)| now.duration_since(*started) < WINDOW);
        let (started, count) = windows
            .entry((limited, client.to_owned()))
            .or_insert((now, 0));
        if now.duration_since(*started) >= WINDOW {
            *started = now;
            *count = 0;
        }
        *count += 1;
        *count <= limited.most()
    }
}

/// The limit a request counts against, if any.
fn limited(method: &Method, path: &str) -> Option<Limited> {
    LIMITED
        .iter()
        .find(|(m, prefix, _)| {
            method.as_str() == *m
                && (path == *prefix || (prefix.ends_with('/') && path.starts_with(prefix)))
        })
        .map(|&(_, _, limited)| limited)
}

/// The client as the proxy reports it: the first `X-Forwarded-For` hop,
/// else `X-Real-IP`.
pub fn client_ip(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|list| list.split(',').next())
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|value| value.to_str().ok())
        })
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .map(str::to_owned)
}

pub async fn enforce(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if let Some(limited) = limited(request.method(), request.uri().path())
        && let Some(client) = client_ip(request.headers())
        && !state.limits.allow(limited, &client, Instant::now())
    {
        return super::api::error(StatusCode::TOO_MANY_REQUESTS, TOO_MANY);
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_is_cut_off_after_the_limit_until_the_window_passes() {
        for (limited, most) in [
            (Limited::EsiFanout, ESI_FANOUT_LIMIT),
            (Limited::Solve, SOLVE_LIMIT),
        ] {
            let limits = RateLimits::default();
            let start = Instant::now();
            for _ in 0..most {
                assert!(limits.allow(limited, "10.0.0.1", start));
            }
            assert!(!limits.allow(limited, "10.0.0.1", start));
            assert!(
                limits.allow(limited, "10.0.0.2", start),
                "other clients are unaffected"
            );
            assert!(
                limits.allow(limited, "10.0.0.1", start + WINDOW),
                "the window resets"
            );
        }
    }

    #[test]
    fn searches_do_not_use_up_what_a_client_may_ask_of_esi() {
        let limits = RateLimits::default();
        let now = Instant::now();
        for _ in 0..=SOLVE_LIMIT {
            limits.allow(Limited::Solve, "10.0.0.1", now);
        }
        assert!(!limits.allow(Limited::Solve, "10.0.0.1", now));
        assert!(limits.allow(Limited::EsiFanout, "10.0.0.1", now));
    }

    #[test]
    fn only_the_fan_out_routes_and_the_solver_are_limited() {
        let post = |path| limited(&Method::POST, path);
        assert_eq!(post("/modules"), Some(Limited::EsiFanout));
        assert_eq!(post("/estimate/42"), Some(Limited::EsiFanout));
        assert_eq!(post("/api/fitting/solve"), Some(Limited::Solve));
        assert_eq!(post("/api/fitting/fit"), None);
        assert_eq!(post("/offers"), None);
        assert_eq!(limited(&Method::GET, "/api/modules/type/1"), None);
    }
}
