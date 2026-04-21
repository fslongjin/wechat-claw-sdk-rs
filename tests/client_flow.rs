use std::time::Duration;

use serde_json::json;
use tempfile::tempdir;
use url::Url;
use wechat_claw_sdk_rs::{
    Error, InboundEvent, MemoryStateStore, QrWaitOptions, SendTextRequest, SendTypingRequest,
    TypingStatus, WeixinClawClient,
};
use wiremock::matchers::{body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn text_request(to_user_id: &str, text: &str) -> SendTextRequest {
    SendTextRequest {
        to_user_id: to_user_id.to_string(),
        text: text.to_string(),
        context_token: None,
    }
}

fn typing_request(to_user_id: &str, status: TypingStatus) -> SendTypingRequest {
    SendTypingRequest {
        to_user_id: to_user_id.to_string(),
        status,
        context_token: None,
    }
}

fn client_with_memory_store() -> WeixinClawClient {
    WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .build()
        .unwrap()
}

async fn attach_test_account(client: &WeixinClawClient, base_url: &str) {
    client
        .attach_account("bot-1", "tok", base_url, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn login_qr_follows_redirect_without_implicit_persistence() {
    let qr_server = MockServer::start().await;
    let redirect_server = MockServer::start().await;
    let redirect_url = Url::parse(&redirect_server.uri()).unwrap();
    let redirect_host = format!(
        "{}://{}:{}",
        redirect_url.scheme(),
        redirect_url.host_str().unwrap(),
        redirect_url.port().unwrap()
    );

    Mock::given(method("GET"))
        .and(path("/ilink/bot/get_bot_qrcode"))
        .and(query_param("bot_type", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "qrcode": "qr-1",
            "qrcode_img_content": "https://example.com/qr-1.png"
        })))
        .mount(&qr_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ilink/bot/get_qrcode_status"))
        .and(query_param("qrcode", "qr-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "scaned_but_redirect",
            "redirect_host": redirect_host
        })))
        .mount(&qr_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ilink/bot/get_qrcode_status"))
        .and(query_param("qrcode", "qr-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "confirmed",
            "bot_token": "bot-token",
            "ilink_bot_id": "bot-1",
            "baseurl": "https://gateway.example",
            "ilink_user_id": "wx-user-1"
        })))
        .mount(&redirect_server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .qr_base_url(qr_server.uri())
        .build()
        .unwrap();

    let start = client.login_qr(None).await.unwrap();
    let result = client
        .wait_for_login(
            &start.session_key,
            QrWaitOptions {
                timeout: Duration::from_secs(2),
            },
        )
        .await
        .unwrap();

    assert_eq!(result.account_id, "bot-1");
    assert!(client.load_account("bot-1").await.unwrap().is_none());
}

#[tokio::test]
async fn attach_account_requires_explicit_credential_store() {
    let client = WeixinClawClient::builder().build().unwrap();

    let err = client
        .attach_account("bot-1", "tok", "https://gateway.example", None)
        .await
        .unwrap_err();
    assert!(format!("{err}").contains("credential store"));
}

#[tokio::test]
async fn state_dir_explicitly_enables_sdk_file_storage() {
    let tmp = tempdir().unwrap();
    let client = WeixinClawClient::builder()
        .state_dir(tmp.path())
        .build()
        .unwrap();

    client
        .attach_account("bot-1", "tok", "https://gateway.example", Some("wx-user-1"))
        .await
        .unwrap();

    let account = client.load_account("bot-1").await.unwrap().unwrap();
    assert_eq!(account.token.as_deref(), Some("tok"));
    assert_eq!(account.user_id.as_deref(), Some("wx-user-1"));
}

#[tokio::test]
async fn poll_once_persists_context_token_and_send_text_reuses_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "get_updates_buf": "sync-2",
            "msgs": [
                {
                    "from_user_id": "user-1",
                    "to_user_id": "bot-1",
                    "context_token": "ctx-1",
                    "item_list": [
                        { "type": 1, "text_item": { "text": "hello" } }
                    ]
                }
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/sendmessage"))
        .and(body_partial_json(json!({
            "msg": {
                "to_user_id": "user-1",
                "context_token": "ctx-1",
                "message_state": 2
            }
        })))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let client = client_with_memory_store();
    attach_test_account(&client, &server.uri()).await;

    let events = client.poll_once("bot-1").await.unwrap();
    assert_eq!(
        client
            .poll_cursor_store()
            .unwrap()
            .load_sync_buf("bot-1")
            .unwrap()
            .as_deref(),
        Some("sync-2")
    );
    match &events[0] {
        InboundEvent::Message(message) => {
            assert_eq!(message.body, "hello");
            assert_eq!(message.context_token.as_deref(), Some("ctx-1"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let message_id = client
        .send_text("bot-1", text_request("user-1", "reply"))
        .await
        .unwrap();
    assert!(!message_id.is_empty());
}

#[tokio::test]
async fn poll_once_only_emits_final_message_after_generating_state() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .and(body_partial_json(json!({ "get_updates_buf": "" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "get_updates_buf": "sync-1",
            "msgs": [
                {
                    "message_id": 101,
                    "from_user_id": "user-1",
                    "to_user_id": "bot-1",
                    "context_token": "ctx-1",
                    "message_state": 1,
                    "item_list": [
                        {
                            "type": 1,
                            "is_completed": false,
                            "text_item": { "text": "hel" }
                        }
                    ]
                }
            ]
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .and(body_partial_json(json!({ "get_updates_buf": "sync-1" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "get_updates_buf": "sync-2",
            "msgs": [
                {
                    "message_id": 101,
                    "from_user_id": "user-1",
                    "to_user_id": "bot-1",
                    "context_token": "ctx-1",
                    "message_state": 2,
                    "item_list": [
                        {
                            "type": 1,
                            "is_completed": true,
                            "text_item": { "text": "hello" }
                        }
                    ]
                }
            ]
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let client = client_with_memory_store();
    attach_test_account(&client, &server.uri()).await;

    let first = client.poll_once("bot-1").await.unwrap();
    assert!(first.is_empty());
    assert_eq!(
        client
            .poll_cursor_store()
            .unwrap()
            .load_sync_buf("bot-1")
            .unwrap()
            .as_deref(),
        Some("sync-1")
    );

    let second = client.poll_once("bot-1").await.unwrap();
    assert_eq!(second.len(), 1);
    match &second[0] {
        InboundEvent::Message(message) => {
            assert_eq!(message.body, "hello");
            assert_eq!(message.context_token.as_deref(), Some("ctx-1"));
            assert_eq!(
                message.raw.message_state,
                Some(wechat_claw_sdk_rs::MessageState::Finish)
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(
        client
            .poll_cursor_store()
            .unwrap()
            .load_sync_buf("bot-1")
            .unwrap()
            .as_deref(),
        Some("sync-2")
    );
}

#[tokio::test]
async fn poll_once_waits_for_completed_items_before_emitting_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .and(body_partial_json(json!({ "get_updates_buf": "" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "get_updates_buf": "sync-1",
            "msgs": [
                {
                    "message_id": 202,
                    "from_user_id": "user-1",
                    "to_user_id": "bot-1",
                    "context_token": "ctx-2",
                    "item_list": [
                        {
                            "type": 1,
                            "is_completed": false,
                            "text_item": { "text": "draft" }
                        }
                    ]
                }
            ]
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .and(body_partial_json(json!({ "get_updates_buf": "sync-1" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "get_updates_buf": "sync-2",
            "msgs": [
                {
                    "message_id": 202,
                    "from_user_id": "user-1",
                    "to_user_id": "bot-1",
                    "context_token": "ctx-2",
                    "item_list": [
                        {
                            "type": 1,
                            "is_completed": true,
                            "text_item": { "text": "done" }
                        }
                    ]
                }
            ]
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let client = client_with_memory_store();
    attach_test_account(&client, &server.uri()).await;

    let first = client.poll_once("bot-1").await.unwrap();
    assert!(first.is_empty());

    let second = client.poll_once("bot-1").await.unwrap();
    assert_eq!(second.len(), 1);
    match &second[0] {
        InboundEvent::Message(message) => {
            assert_eq!(message.body, "done");
            assert_eq!(message.context_token.as_deref(), Some("ctx-2"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[tokio::test]
async fn session_expired_pauses_outbound_requests_until_cooldown_passes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": -14,
            "errcode": -14,
            "errmsg": "expired"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/sendmessage"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .session_pause_duration(Duration::from_millis(40))
        .build()
        .unwrap();
    attach_test_account(&client, &server.uri()).await;

    let events = client.poll_once("bot-1").await.unwrap();
    assert!(matches!(events[0], InboundEvent::SessionPaused { .. }));
    assert!(
        client
            .send_text("bot-1", text_request("user-1", "blocked"))
            .await
            .is_err()
    );

    tokio::time::sleep(Duration::from_millis(60)).await;
    let sent = client
        .send_text("bot-1", text_request("user-1", "works"))
        .await
        .unwrap();
    assert!(!sent.is_empty());
}

#[tokio::test]
async fn send_typing_noops_when_get_config_has_no_typing_ticket() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getconfig"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0
        })))
        .mount(&server)
        .await;

    let client = client_with_memory_store();
    attach_test_account(&client, &server.uri()).await;

    client
        .send_typing("bot-1", typing_request("user-1", TypingStatus::Typing))
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let get_config_calls = requests
        .iter()
        .filter(|request| request.url.path() == "/ilink/bot/getconfig")
        .count();
    let send_typing_calls = requests
        .iter()
        .filter(|request| request.url.path() == "/ilink/bot/sendtyping")
        .count();
    assert_eq!(get_config_calls, 1);
    assert_eq!(send_typing_calls, 0);
}

#[tokio::test]
async fn send_typing_noops_when_get_config_returns_blank_typing_ticket() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getconfig"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "typing_ticket": ""
        })))
        .mount(&server)
        .await;

    let client = client_with_memory_store();
    attach_test_account(&client, &server.uri()).await;

    client
        .send_typing("bot-1", typing_request("user-1", TypingStatus::Typing))
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let send_typing_calls = requests
        .iter()
        .filter(|request| request.url.path() == "/ilink/bot/sendtyping")
        .count();
    assert_eq!(send_typing_calls, 0);
}

#[tokio::test]
async fn send_typing_propagates_get_config_protocol_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getconfig"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": -1,
            "errmsg": "missing typing ticket"
        })))
        .mount(&server)
        .await;

    let client = client_with_memory_store();
    attach_test_account(&client, &server.uri()).await;

    let err = client
        .send_typing("bot-1", typing_request("user-1", TypingStatus::Typing))
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        Error::Protocol {
            label: "getConfig",
            ret: Some(-1),
            ..
        }
    ));
}

#[tokio::test]
async fn send_typing_sends_request_when_typing_ticket_is_available() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getconfig"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "typing_ticket": "ticket-1"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/sendtyping"))
        .and(body_partial_json(json!({
            "ilink_user_id": "user-1",
            "typing_ticket": "ticket-1",
            "status": 1
        })))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let client = client_with_memory_store();
    attach_test_account(&client, &server.uri()).await;

    client
        .send_typing("bot-1", typing_request("user-1", TypingStatus::Typing))
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let send_typing_calls = requests
        .iter()
        .filter(|request| request.url.path() == "/ilink/bot/sendtyping")
        .count();
    assert_eq!(send_typing_calls, 1);
}
