//! The real HTTP transport against a local mock server: headers, status mapping, error bodies.

use agent_core::api::Request;
use agent_core::transport::{ApiError, HttpTransport, Transport};
use wiremock::matchers::{body_partial_json, header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn sends_bearer_and_json_and_maps_statuses() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer wfd_abc"))
        .and(header("content-type", "application/json"))
        .and(body_partial_json(serde_json::json!({"action": "policy"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"monitoring_enabled": true})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(serde_json::json!({"action": "enroll"})))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({"error": "Code already used"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(serde_json::json!({"action": "events"})))
        .respond_with(ResponseTemplate::new(422).set_body_json(serde_json::json!({"error": "events must be an array"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(serde_json::json!({"action": "session_end"})))
        .respond_with(ResponseTemplate::new(503).set_body_string("upstream down"))
        .mount(&server)
        .await;

    let t = HttpTransport::new(server.uri(), "1.0.0").unwrap();

    let ok = t.call(Some("wfd_abc"), &Request::Policy {}).await.unwrap();
    assert_eq!(ok.body["monitoring_enabled"], true);
    assert!(ok.server_date.is_some(), "Date header is read for clock correction");

    let enroll = Request::Enroll {
        enrollment_code: "WF-XXXX-XXXX".into(),
        device_name: "TEST-PC".into(),
        platform: "windows".into(),
        os_version: "Windows 11 23H2".into(),
        agent_version: "1.0.0".into(),
    };
    assert_eq!(t.call(None, &enroll).await.unwrap_err(), ApiError::Unauthorized("Code already used".into()));

    let ev = Request::Events { session_id: "s".into(), events: vec![] };
    assert_eq!(t.call(Some("wfd_abc"), &ev).await.unwrap_err(), ApiError::Client(422, "events must be an array".into()));

    let end = Request::SessionEnd { session_id: "s".into(), reason: "clock_out".into(), ended_at: None };
    let e = t.call(Some("wfd_abc"), &end).await.unwrap_err();
    assert!(matches!(e, ApiError::Server(503, _)) && e.is_retryable());

    // Enrol must not carry an Authorization header.
    let reqs = server.received_requests().await.unwrap();
    let enroll_req = reqs.iter().find(|r| String::from_utf8_lossy(&r.body).contains("\"enroll\"")).unwrap();
    assert!(enroll_req.headers.get("authorization").is_none());
}

#[tokio::test]
async fn unreachable_host_is_a_network_error() {
    let t = HttpTransport::new("http://127.0.0.1:9", "1.0.0").unwrap();
    let e = t.call(Some("x"), &Request::Policy {}).await.unwrap_err();
    assert!(matches!(e, ApiError::Network(_)), "{e:?}");
}
