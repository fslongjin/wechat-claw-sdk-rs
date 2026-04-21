use std::fs;

use serde_json::json;
use tempfile::tempdir;
use wechat_claw_sdk_rs::media::upload_image_to_weixin;
use wechat_claw_sdk_rs::{MemoryStateStore, SendMediaRequest, WeixinClawClient, WeixinGateway};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn upload_image_supports_upload_param_flow() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getuploadurl"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "upload_param": "up-param"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/upload"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-encrypted-param", "dl-param"))
        .mount(&server)
        .await;

    let tmp = tempdir().unwrap();
    let file_path = tmp.path().join("photo.png");
    fs::write(&file_path, b"fake-image-data").unwrap();

    let uploaded = upload_image_to_weixin(
        &WeixinGateway::default(),
        &server.uri(),
        Some("tok"),
        &server.uri(),
        "user-1",
        &file_path,
    )
    .await
    .unwrap();

    assert_eq!(uploaded.download_encrypted_query_param, "dl-param");
    assert!(uploaded.file_size > 0);
}

#[tokio::test]
async fn upload_image_supports_upload_full_url_flow() {
    let server = MockServer::start().await;
    let upload_full_url = format!(
        "{}/custom/upload?encrypted_query_param=x&filekey=y",
        server.uri()
    );
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getuploadurl"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "upload_full_url": upload_full_url
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/custom/upload"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-encrypted-param", "dl-full"))
        .mount(&server)
        .await;

    let tmp = tempdir().unwrap();
    let file_path = tmp.path().join("photo.png");
    fs::write(&file_path, b"fake-image-data").unwrap();

    let uploaded = upload_image_to_weixin(
        &WeixinGateway::default(),
        &server.uri(),
        Some("tok"),
        "https://unused-cdn.example",
        "user-1",
        &file_path,
    )
    .await
    .unwrap();

    assert_eq!(uploaded.download_encrypted_query_param, "dl-full");
}

#[tokio::test]
async fn send_media_sends_caption_then_media_item() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/getuploadurl"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "upload_param": "up-param"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/upload"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-encrypted-param", "dl-param"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/ilink/bot/sendmessage"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let tmp = tempdir().unwrap();
    let file_path = tmp.path().join("photo.png");
    fs::write(&file_path, b"fake-image-data").unwrap();

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .cdn_base_url(server.uri())
        .build()
        .unwrap();
    client
        .connect_account("bot-1", "tok", &server.uri(), None)
        .await
        .unwrap();

    let message_id = client
        .send_media(
            "bot-1",
            SendMediaRequest {
                to_user_id: "user-1".to_string(),
                text: "caption".to_string(),
                path: file_path,
                context_token: Some("ctx-1".to_string()),
            },
        )
        .await
        .unwrap();
    assert!(!message_id.is_empty());

    let requests = server.received_requests().await.unwrap();
    let send_calls = requests
        .iter()
        .filter(|request| request.url.path() == "/ilink/bot/sendmessage")
        .count();
    assert_eq!(send_calls, 2);
}
