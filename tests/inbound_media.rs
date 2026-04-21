use std::sync::{Arc, Mutex};

use base64::Engine;
use serde_json::json;
use tempfile::tempdir;
use wechat_claw_sdk_rs::media::cdn::encrypt_aes_ecb;
use wechat_claw_sdk_rs::{
    InboundEvent, InboundMediaHandleRequest, InboundMediaHandler, InboundMediaKind,
    InboundMediaPayload, InboundMediaPolicy, InboundMediaRole, InboundMediaSource,
    MemoryStateStore, WeixinClawClient,
};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct CaptureHandler {
    calls: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl InboundMediaHandler for CaptureHandler {
    fn handle_media<'a>(
        &'a self,
        request: InboundMediaHandleRequest,
    ) -> wechat_claw_sdk_rs::inbound::InboundMediaHandlerFuture<'a> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(request.bytes.as_ref().to_vec());
            Ok(InboundMediaPayload::Stored {
                id: format!("media-{}", request.media_index),
                path: None,
            })
        })
    }
}

#[tokio::test]
async fn poll_once_collects_multiple_media_and_skips_media_quote_prefix_without_type() {
    let server = MockServer::start().await;
    let key = [7u8; 16];
    let encrypted_direct = encrypt_aes_ecb(b"direct-image", key);
    let encrypted_file = encrypt_aes_ecb(b"file-bytes", key);
    let key_hex = hex_key(key);
    let key_base64_hex = base64::engine::general_purpose::STANDARD.encode(key_hex.as_bytes());

    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "get_updates_buf": "sync-3",
            "msgs": [{
                "message_id": 501,
                "from_user_id": "user-1",
                "to_user_id": "bot-1",
                "item_list": [
                    {
                        "type": 2,
                        "image_item": {
                            "aeskey": key_hex,
                            "media": { "full_url": format!("{}/cdn/direct-image", server.uri()) }
                        }
                    },
                    {
                        "type": 1,
                        "text_item": { "text": "reply" },
                        "ref_msg": {
                            "title": "quoted image",
                            "message_item": {
                                "image_item": {
                                    "aeskey": "07070707070707070707070707070707",
                                    "media": { "full_url": format!("{}/cdn/quoted-image", server.uri()) }
                                }
                            }
                        }
                    },
                    {
                        "type": 4,
                        "file_item": {
                            "file_name": "demo.pdf",
                            "media": {
                                "encrypt_query_param": "file-param",
                                "aes_key": key_base64_hex
                            }
                        }
                    }
                ]
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cdn/direct-image"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(encrypted_direct.clone()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cdn/quoted-image"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(encrypted_direct))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/download"))
        .and(query_param("encrypted_query_param", "file-param"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(encrypted_file))
        .mount(&server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .cdn_base_url(server.uri())
        .build()
        .unwrap();
    attach_test_account(&client, &server).await;

    let events = client.poll_once("bot-1").await.unwrap();
    let message = first_message(&events);

    assert_eq!(message.body, "reply");
    assert_eq!(message.media.len(), 3);
    assert_eq!(
        message.primary_media().unwrap().kind,
        InboundMediaKind::Image
    );
    assert_eq!(message.media[0].role, InboundMediaRole::Primary);
    assert_eq!(message.media[0].source, InboundMediaSource::Message);
    assert!(matches!(
        message.media[0].payload,
        InboundMediaPayload::Memory(_)
    ));
    assert_eq!(message.media[1].role, InboundMediaRole::Quoted);
    assert_eq!(message.media[1].source, InboundMediaSource::Reference);
    assert_eq!(message.media[2].role, InboundMediaRole::Additional);
    assert_eq!(message.media[2].mime.as_deref(), Some("application/pdf"));

    let InboundMediaPayload::Memory(bytes) = &message.media[2].payload else {
        panic!("expected memory payload");
    };
    assert_eq!(bytes.as_ref(), b"file-bytes");
}

#[tokio::test]
async fn poll_once_keeps_voice_transcript_and_media() {
    let server = MockServer::start().await;
    let key = [9u8; 16];
    let encrypted_voice = encrypt_aes_ecb(b"voice-bytes", key);
    let key_base64 = base64::engine::general_purpose::STANDARD.encode(key);

    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ret": 0,
            "get_updates_buf": "sync-voice",
            "msgs": [{
                "from_user_id": "user-voice",
                "to_user_id": "bot-1",
                "item_list": [{
                    "type": 3,
                    "voice_item": {
                        "text": "spoken text",
                        "media": {
                            "full_url": format!("{}/cdn/voice", server.uri()),
                            "aes_key": key_base64
                        }
                    }
                }]
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cdn/voice"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(encrypted_voice))
        .mount(&server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .cdn_base_url(server.uri())
        .build()
        .unwrap();
    attach_test_account(&client, &server).await;

    let events = client.poll_once("bot-1").await.unwrap();
    let message = first_message(&events);

    assert_eq!(message.body, "spoken text");
    assert_eq!(message.media.len(), 1);
    assert_eq!(message.media[0].kind, InboundMediaKind::Voice);
    let InboundMediaPayload::Memory(bytes) = &message.media[0].payload else {
        panic!("expected memory payload");
    };
    assert_eq!(bytes.as_ref(), b"voice-bytes");
}

#[tokio::test]
async fn inbound_media_policy_temp_writes_temp_file() {
    let server = MockServer::start().await;
    let key = [3u8; 16];
    let encrypted = encrypt_aes_ecb(b"temp-bytes", key);
    let dir = tempdir().unwrap();

    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(image_update(
            "temp-1",
            format!("{}/cdn/temp-image", server.uri()),
            hex_key(key),
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cdn/temp-image"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(encrypted))
        .mount(&server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .cdn_base_url(server.uri())
        .inbound_media_policy(InboundMediaPolicy::Temp {
            dir: Some(dir.path().to_path_buf()),
        })
        .build()
        .unwrap();
    attach_test_account(&client, &server).await;

    let events = client.poll_once("bot-1").await.unwrap();
    let message = first_message(&events);
    let InboundMediaPayload::TempFile(path) = &message.media[0].payload else {
        panic!("expected temp file payload");
    };
    assert!(path.starts_with(dir.path()));
    assert_eq!(tokio::fs::read(path).await.unwrap(), b"temp-bytes");
}

#[tokio::test]
async fn inbound_media_policy_directory_writes_stored_payload() {
    let server = MockServer::start().await;
    let key = [4u8; 16];
    let encrypted = encrypt_aes_ecb(b"dir-bytes", key);
    let dir = tempdir().unwrap();

    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(image_update(
            "dir-1",
            format!("{}/cdn/dir-image", server.uri()),
            hex_key(key),
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cdn/dir-image"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(encrypted))
        .mount(&server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .cdn_base_url(server.uri())
        .inbound_media_policy(InboundMediaPolicy::Directory(dir.path().to_path_buf()))
        .build()
        .unwrap();
    attach_test_account(&client, &server).await;

    let events = client.poll_once("bot-1").await.unwrap();
    let message = first_message(&events);
    let InboundMediaPayload::Stored { id, path } = &message.media[0].payload else {
        panic!("expected stored payload");
    };
    assert!(!id.is_empty());
    let path = path.as_ref().expect("stored path");
    assert!(path.starts_with(dir.path()));
    assert_eq!(tokio::fs::read(path).await.unwrap(), b"dir-bytes");
}

#[tokio::test]
async fn inbound_media_policy_skip_download_returns_deferred() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(image_update(
            "skip-1",
            format!("{}/cdn/skip-image", server.uri()),
            "01010101010101010101010101010101".to_string(),
        )))
        .mount(&server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .cdn_base_url(server.uri())
        .inbound_media_policy(InboundMediaPolicy::SkipDownload)
        .build()
        .unwrap();
    attach_test_account(&client, &server).await;

    let events = client.poll_once("bot-1").await.unwrap();
    let message = first_message(&events);
    assert!(matches!(
        message.media[0].payload,
        InboundMediaPayload::Deferred
    ));
}

#[tokio::test]
async fn custom_inbound_media_handler_receives_downloaded_bytes() {
    let server = MockServer::start().await;
    let key = [5u8; 16];
    let encrypted = encrypt_aes_ecb(b"handled-bytes", key);
    let calls = Arc::new(Mutex::new(Vec::new()));

    Mock::given(method("POST"))
        .and(path("/ilink/bot/getupdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(image_update(
            "custom-1",
            format!("{}/cdn/custom-image", server.uri()),
            hex_key(key),
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cdn/custom-image"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(encrypted))
        .mount(&server)
        .await;

    let client = WeixinClawClient::builder()
        .state_store(MemoryStateStore::new())
        .cdn_base_url(server.uri())
        .inbound_media_handler(CaptureHandler {
            calls: calls.clone(),
        })
        .build()
        .unwrap();
    attach_test_account(&client, &server).await;

    let events = client.poll_once("bot-1").await.unwrap();
    let message = first_message(&events);
    assert!(matches!(
        message.media[0].payload,
        InboundMediaPayload::Stored { .. }
    ));
    let captured = calls.lock().unwrap();
    assert_eq!(captured.as_slice(), &[b"handled-bytes".to_vec()]);
}

fn image_update(message_id: &str, full_url: String, aeskey_hex: String) -> serde_json::Value {
    json!({
        "ret": 0,
        "get_updates_buf": format!("sync-{message_id}"),
        "msgs": [{
            "message_id": 700,
            "from_user_id": "user-1",
            "to_user_id": "bot-1",
            "item_list": [{
                "type": 2,
                "image_item": {
                    "aeskey": aeskey_hex,
                    "media": { "full_url": full_url }
                }
            }]
        }]
    })
}

fn hex_key(key: [u8; 16]) -> String {
    key.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn attach_test_account(client: &WeixinClawClient, server: &MockServer) {
    client
        .attach_account("bot-1", "tok", &server.uri(), None)
        .await
        .unwrap();
}

fn first_message(events: &[InboundEvent]) -> &wechat_claw_sdk_rs::InboundMessage {
    match events.first() {
        Some(InboundEvent::Message(message)) => message,
        _ => panic!("expected message event"),
    }
}

#[test]
fn inbound_media_payload_remains_cloneable_and_comparable() {
    let payload = InboundMediaPayload::Memory(Arc::<[u8]>::from(b"abc".to_vec()));
    assert_eq!(payload.clone(), payload);
}
