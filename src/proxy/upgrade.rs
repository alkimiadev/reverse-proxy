use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::proxy::error::ProxyError;

pub const REFUSED_UPGRADE_WARN_WINDOW: Duration = Duration::from_secs(60);

const COALESCING_MAP_MAX_ENTRIES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeIntent {
    pub wants_upgrade: bool,
    pub is_connect: bool,
    pub extended_connect: bool,
    pub upgrade_token: Option<String>,
}

impl UpgradeIntent {
    pub fn is_upgrade_shaped(&self) -> bool {
        self.wants_upgrade || self.is_connect || self.extended_connect
    }

    pub fn h1_upgrade_claimable(&self) -> bool {
        self.wants_upgrade && !self.extended_connect && self.upgrade_token.is_some()
    }

    pub fn refusal_status(&self) -> StatusCode {
        if self.is_connect && !self.extended_connect {
            StatusCode::METHOD_NOT_ALLOWED
        } else {
            StatusCode::NOT_IMPLEMENTED
        }
    }
}

pub fn detect_upgrade_intent(method: &Method, headers: &HeaderMap) -> UpgradeIntent {
    let connection_has_upgrade = headers
        .get_all(axum::http::header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    let has_upgrade_header = headers.contains_key(axum::http::header::UPGRADE);
    let wants_upgrade = connection_has_upgrade && has_upgrade_header;
    let is_connect = method == Method::CONNECT;
    let upgrade_token = headers
        .get(axum::http::header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_string());
    UpgradeIntent {
        wants_upgrade,
        is_connect,
        extended_connect: false,
        upgrade_token,
    }
}

pub fn refuse_upgrade(intent: UpgradeIntent) -> Response {
    if intent.is_connect && !intent.extended_connect {
        ProxyError::ConnectMethodNotAllowed.into_response()
    } else {
        ProxyError::UpgradeNotSupported.into_response()
    }
}

pub struct RefusalWarnCoalescer {
    window: Duration,
    last_warned: Mutex<HashMap<(String, String), Instant>>,
}

impl Default for RefusalWarnCoalescer {
    fn default() -> Self {
        Self::new(REFUSED_UPGRADE_WARN_WINDOW)
    }
}

impl RefusalWarnCoalescer {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_warned: Mutex::new(HashMap::new()),
        }
    }

    pub fn should_warn(&self, host: &str, path: &str, now: Instant) -> bool {
        let mut map = self
            .last_warned
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map.len() >= COALESCING_MAP_MAX_ENTRIES {
            let window = self.window;
            map.retain(|_, last| now.duration_since(*last) < window);
        }
        let key = (host.to_string(), path.to_string());
        match map.get(&key) {
            Some(&last) if now.duration_since(last) < self.window => false,
            _ => {
                map.insert(key, now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent_for(method: &str, headers: &[(&'static str, &'static str)]) -> UpgradeIntent {
        let mut header_map = HeaderMap::new();
        for (name, value) in headers {
            header_map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_static(value),
            );
        }
        let method = axum::http::Method::from_bytes(method.as_bytes()).unwrap();
        detect_upgrade_intent(&method, &header_map)
    }

    #[test]
    fn plain_get_is_not_upgrade_shaped() {
        let intent = intent_for("GET", &[("connection", "keep-alive")]);
        assert!(!intent.is_upgrade_shaped());
        assert!(!intent.wants_upgrade);
        assert!(!intent.is_connect);
    }

    #[test]
    fn get_with_upgrade_token_and_header_is_upgrade() {
        let intent = intent_for(
            "GET",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        assert!(intent.is_upgrade_shaped());
        assert!(intent.wants_upgrade);
    }

    #[test]
    fn detection_is_case_insensitive() {
        let intent = intent_for(
            "GET",
            &[("connection", "UPGRADE"), ("upgrade", "WebSocket")],
        );
        assert!(intent.is_upgrade_shaped());
        assert!(intent.wants_upgrade);
    }

    #[test]
    fn multiple_connection_headers_are_all_inspected() {
        let mut header_map = HeaderMap::new();
        for value in ["keep-alive", "Upgrade"] {
            header_map.append(
                axum::http::header::CONNECTION,
                axum::http::HeaderValue::from_static(value),
            );
        }
        header_map.insert(
            axum::http::header::UPGRADE,
            axum::http::HeaderValue::from_static("websocket"),
        );
        let intent = detect_upgrade_intent(&axum::http::Method::GET, &header_map);
        assert!(intent.is_upgrade_shaped());
        assert!(intent.wants_upgrade);
    }

    #[test]
    fn comma_separated_connection_tokens_are_matched() {
        let intent = intent_for(
            "GET",
            &[("connection", "keep-alive, Upgrade"), ("upgrade", "websocket")],
        );
        assert!(intent.is_upgrade_shaped());
        assert!(intent.wants_upgrade);
    }

    #[test]
    fn upgrade_header_without_connection_upgrade_token_is_not_upgrade() {
        let intent = intent_for(
            "GET",
            &[("connection", "keep-alive"), ("upgrade", "websocket")],
        );
        assert!(!intent.is_upgrade_shaped());
        assert!(!intent.wants_upgrade);
    }

    #[test]
    fn connection_upgrade_token_without_upgrade_header_is_not_upgrade() {
        let intent = intent_for("GET", &[("connection", "upgrade")]);
        assert!(!intent.is_upgrade_shaped());
        assert!(!intent.wants_upgrade);
    }

    #[test]
    fn connect_method_is_connect_intent() {
        let intent = intent_for("CONNECT", &[]);
        assert!(intent.is_upgrade_shaped());
        assert!(intent.is_connect);
        assert!(!intent.wants_upgrade);
    }

    #[test]
    fn connect_refusal_is_method_not_allowed() {
        let intent = intent_for("CONNECT", &[]);
        assert_eq!(intent.refusal_status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn get_upgrade_refusal_is_not_implemented() {
        let intent = intent_for(
            "GET",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        assert_eq!(intent.refusal_status(), StatusCode::NOT_IMPLEMENTED);
    }

    #[test]
    fn extended_connect_refusal_is_not_implemented() {
        let intent = UpgradeIntent {
            wants_upgrade: false,
            is_connect: true,
            extended_connect: true,
            upgrade_token: None,
        };
        assert!(intent.is_upgrade_shaped());
        assert_eq!(intent.refusal_status(), StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn refuse_upgrade_connect_returns_405() {
        let resp = refuse_upgrade(intent_for("CONNECT", &[]));
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn refuse_upgrade_h1_returns_501() {
        let resp = refuse_upgrade(intent_for(
            "GET",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        ));
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn refuse_upgrade_extended_connect_returns_501() {
        let resp = refuse_upgrade(UpgradeIntent {
            wants_upgrade: false,
            is_connect: true,
            extended_connect: true,
            upgrade_token: None,
        });
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn refuse_upgrade_h1_body_names_limitation_plainly() {
        let resp = refuse_upgrade(intent_for(
            "GET",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        ));
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"Websocket Upgrade Not Supported");
    }

    #[tokio::test]
    async fn refuse_upgrade_connect_body_is_method_not_allowed() {
        let resp = refuse_upgrade(intent_for("CONNECT", &[]));
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"Method Not Allowed");
    }

    #[tokio::test]
    async fn h1_upgrade_claimable_requires_upgrade_token() {
        let intent = intent_for(
            "GET",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        assert!(intent.h1_upgrade_claimable());
        let intent = intent_for("GET", &[("connection", "upgrade")]);
        assert!(!intent.h1_upgrade_claimable());
    }

    #[test]
    fn coalescer_warns_once_per_window() {
        let coalescer = RefusalWarnCoalescer::new(Duration::from_secs(60));
        let now = Instant::now();
        assert!(coalescer.should_warn("git.alk.dev", "/-/ws", now));
        assert!(!coalescer.should_warn("git.alk.dev", "/-/ws", now + Duration::from_secs(10)));
        assert!(!coalescer.should_warn("git.alk.dev", "/-/ws", now + Duration::from_secs(59)));
        assert!(coalescer.should_warn("git.alk.dev", "/-/ws", now + Duration::from_secs(61)));
    }

    #[test]
    fn coalescer_keys_are_host_and_path() {
        let coalescer = RefusalWarnCoalescer::new(Duration::from_secs(60));
        let now = Instant::now();
        assert!(coalescer.should_warn("git.alk.dev", "/-/ws", now));
        assert!(!coalescer.should_warn("git.alk.dev", "/-/ws", now));
        assert!(coalescer.should_warn("git.alk.dev", "/other", now));
        assert!(coalescer.should_warn("alk.dev", "/-/ws", now));
    }

    #[test]
    fn coalescer_window_is_one_minute_by_default() {
        let coalescer = RefusalWarnCoalescer::default();
        let now = Instant::now();
        assert!(coalescer.should_warn("host", "/path", now));
        assert!(!coalescer.should_warn("host", "/path", now + Duration::from_secs(59)));
        assert!(coalescer.should_warn("host", "/path", now + Duration::from_secs(61)));
    }
}
