use std::time::Duration;

use serde_json::json;
use wechat_claw_sdk_rs::protocol::api::WeixinGateway;
use wiremock::matchers::{
    body_partial_json, body_string_contains, header, header_exists, method, path, query_param,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn get_updates_sends_expected_headers_and_base_info() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .and(header("authorizationtype", "ilink_bot_token"))
        .and(header("authorization", "Bearer tok"))
        .and(header("ilink-app-id", "bot"))
        .and(header_exists("x-wechat-uin"))
        .and(body_partial_json(json!({ "get_updates_buf": "old-buf" })))
        .and(body_string_contains("\"channel_version\""))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "msgs": [],
            "get_updates_buf": "new-buf"
        })))
        .mount(&server)
        .await;

    let gateway = WeixinGateway::default();
    let response = gateway
        .get_updates(&server.uri(), Some("tok"), Some("old-buf"), None)
        .await
        .unwrap();

    assert_eq!(response.ret, Some(0));
    assert_eq!(response.get_updates_buf.as_deref(), Some("new-buf"));
}

#[tokio::test]
async fn get_updates_treats_client_timeout_as_empty_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(80))
                .set_body_json(json!({
                    "ret": 0,
                    "msgs": [],
                    "get_updates_buf": "should-not-arrive"
                })),
        )
        .mount(&server)
        .await;

    let gateway = WeixinGateway::default();
    let response = gateway
        .get_updates(
            &server.uri(),
            None,
            Some("carry-forward"),
            Some(Duration::from_millis(10)),
        )
        .await
        .unwrap();

    assert_eq!(response.ret, Some(0));
    assert!(response.msgs.is_empty());
    assert_eq!(response.get_updates_buf.as_deref(), Some("carry-forward"));
}

#[tokio::test]
async fn qr_endpoints_use_get_requests() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ilink/bot/get_bot_qrcode"))
        .and(query_param("bot_type", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "qrcode": "qr-token",
            "qrcode_img_content": "https://example.com/qr.png"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ilink/bot/get_qrcode_status"))
        .and(query_param("qrcode", "qr-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "confirmed",
            "ilink_bot_id": "bot-1",
            "bot_token": "tok"
        })))
        .mount(&server)
        .await;

    let gateway = WeixinGateway::default();
    let qr = gateway.fetch_qr_code(&server.uri(), "3").await.unwrap();
    let status = gateway
        .poll_qr_status(&server.uri(), qr.qrcode.as_deref().unwrap())
        .await
        .unwrap();

    assert_eq!(qr.qrcode.as_deref(), Some("qr-token"));
    assert_eq!(status.ilink_bot_id.as_deref(), Some("bot-1"));
}
