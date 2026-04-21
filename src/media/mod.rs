use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use mime_guess::MimeGuess;
use reqwest::header::CONTENT_TYPE;

use crate::error::{Error, Result};
use crate::inbound::{
    InboundMedia, InboundMediaAesKeySource, InboundMediaKind, InboundMediaPayload,
    InboundMediaPolicy, SelectedInboundMedia,
};
use crate::media::cdn::{
    aes_ecb_padded_size, build_cdn_download_url, decrypt_aes_ecb, download_cdn_payload,
    parse_inbound_aes_key, upload_buffer_to_cdn,
};
use crate::protocol::api::WeixinGateway;
use crate::protocol::types::{
    CDNMedia, GetUploadUrlReq, MessageItem, MessageItemType, UploadMediaType,
};

pub mod cdn;

const DEFAULT_REMOTE_EXTENSION: &str = "bin";
pub(crate) const DEFAULT_ATTACHMENT_FILE_NAME: &str = "file.bin";

#[derive(Debug, Clone)]
pub struct UploadedFileInfo {
    pub filekey: String,
    pub download_encrypted_query_param: String,
    pub aeskey_hex: String,
    pub file_size: u64,
    pub file_size_ciphertext: u64,
}

impl UploadedFileInfo {
    pub fn to_cdn_media(&self) -> Result<CDNMedia> {
        let aes_key = hex_to_bytes(&self.aeskey_hex)?;
        Ok(CDNMedia {
            encrypt_query_param: Some(self.download_encrypted_query_param.clone()),
            aes_key: Some(base64::engine::general_purpose::STANDARD.encode(aes_key)),
            encrypt_type: Some(1),
            full_url: None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SendMediaRequest {
    pub path: PathBuf,
    pub text: String,
}

pub async fn download_remote_media_to_temp(
    client: &reqwest::Client,
    url: &str,
    dest_dir: &Path,
) -> Result<PathBuf> {
    let response = client.get(url).send().await?;
    if !response.status().is_success() {
        return Err(Error::InvalidResponse(format!(
            "remote media download failed: {} {}",
            response.status(),
            url
        )));
    }
    tokio::fs::create_dir_all(dest_dir).await?;
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let extension = extension_from_url_or_content_type(url, content_type)
        .unwrap_or_else(|| DEFAULT_REMOTE_EXTENSION.to_string());
    let file_path = dest_dir.join(format!("weixin-remote.{}", extension));
    let bytes = response.bytes().await?;
    tokio::fs::write(&file_path, bytes).await?;
    Ok(file_path)
}

pub(crate) async fn download_inbound_media(
    client: &reqwest::Client,
    cdn_base_url: &str,
    selected: &SelectedInboundMedia,
) -> Result<Arc<[u8]>> {
    let url = resolve_inbound_download_url(cdn_base_url, selected)?;
    let payload = download_cdn_payload(client, &url).await?;
    let bytes = if selected.download.plaintext {
        payload
    } else {
        let key = selected
            .download
            .aes_key
            .as_deref()
            .ok_or_else(|| Error::InvalidInput("missing inbound media aes key".to_string()))?;
        let key = parse_inbound_aes_key(
            key,
            selected.download.aes_key_source == Some(InboundMediaAesKeySource::ImageItemAesKey),
        )?;
        decrypt_aes_ecb(&payload, key)?
    };
    Ok(Arc::<[u8]>::from(bytes))
}

pub(crate) async fn persist_inbound_media(
    media: &InboundMedia,
    bytes: &[u8],
    policy: &InboundMediaPolicy,
) -> Result<InboundMediaPayload> {
    match policy {
        InboundMediaPolicy::Memory => Ok(InboundMediaPayload::Memory(Arc::<[u8]>::from(bytes))),
        InboundMediaPolicy::SkipDownload => Ok(InboundMediaPayload::Deferred),
        InboundMediaPolicy::Temp { dir } => {
            let dir = dir.clone().unwrap_or_else(default_inbound_temp_dir);
            let file_path = write_inbound_media_to_dir(&dir, media, bytes).await?;
            Ok(InboundMediaPayload::TempFile(file_path))
        }
        InboundMediaPolicy::Directory(dir) => {
            let file_path = write_inbound_media_to_dir(dir, media, bytes).await?;
            Ok(InboundMediaPayload::Stored {
                id: stored_media_id(&file_path),
                path: Some(file_path),
            })
        }
    }
}

pub async fn upload_file_to_weixin(
    gateway: &WeixinGateway,
    base_url: &str,
    token: Option<&str>,
    cdn_base_url: &str,
    to_user_id: &str,
    path: &Path,
    media_type: UploadMediaType,
) -> Result<UploadedFileInfo> {
    let plaintext = tokio::fs::read(path).await?;
    let rawsize = plaintext.len() as u64;
    let rawfilemd5 = format!("{:x}", md5::compute(&plaintext));
    let filesize = aes_ecb_padded_size(rawsize);
    let filekey = uuid::Uuid::new_v4().simple().to_string();
    let aeskey = rand::random::<[u8; 16]>();
    let req = GetUploadUrlReq {
        filekey: Some(filekey.clone()),
        media_type: Some(media_type),
        to_user_id: Some(to_user_id.to_string()),
        rawsize: Some(rawsize),
        rawfilemd5: Some(rawfilemd5),
        filesize: Some(filesize),
        no_need_thumb: Some(true),
        aeskey: Some(bytes_to_hex(&aeskey)),
        ..Default::default()
    };
    let upload = gateway.get_upload_url(base_url, token, req, None).await?;
    let upload_full_url = upload.upload_full_url.as_deref();
    let upload_param = upload.upload_param.as_deref();
    if upload_full_url.is_none() && upload_param.is_none() {
        return Err(Error::InvalidResponse(
            "getUploadUrl returned neither upload_full_url nor upload_param".to_string(),
        ));
    }
    let download_param = upload_buffer_to_cdn(
        &gateway.http_client(),
        &plaintext,
        upload_full_url,
        upload_param,
        &filekey,
        cdn_base_url,
        aeskey,
    )
    .await?;

    Ok(UploadedFileInfo {
        filekey,
        download_encrypted_query_param: download_param,
        aeskey_hex: bytes_to_hex(&aeskey),
        file_size: rawsize,
        file_size_ciphertext: filesize,
    })
}

pub async fn upload_file_attachment_to_weixin(
    gateway: &WeixinGateway,
    base_url: &str,
    token: Option<&str>,
    cdn_base_url: &str,
    to_user_id: &str,
    path: &Path,
) -> Result<UploadedFileInfo> {
    upload_file_to_weixin(
        gateway,
        base_url,
        token,
        cdn_base_url,
        to_user_id,
        path,
        UploadMediaType::File,
    )
    .await
}

pub async fn upload_image_to_weixin(
    gateway: &WeixinGateway,
    base_url: &str,
    token: Option<&str>,
    cdn_base_url: &str,
    to_user_id: &str,
    path: &Path,
) -> Result<UploadedFileInfo> {
    upload_file_to_weixin(
        gateway,
        base_url,
        token,
        cdn_base_url,
        to_user_id,
        path,
        UploadMediaType::Image,
    )
    .await
}

pub async fn upload_video_to_weixin(
    gateway: &WeixinGateway,
    base_url: &str,
    token: Option<&str>,
    cdn_base_url: &str,
    to_user_id: &str,
    path: &Path,
) -> Result<UploadedFileInfo> {
    upload_file_to_weixin(
        gateway,
        base_url,
        token,
        cdn_base_url,
        to_user_id,
        path,
        UploadMediaType::Video,
    )
    .await
}

pub fn mime_kind(path: &Path) -> Option<String> {
    let guess = MimeGuess::from_path(path).first_raw()?;
    Some(guess.to_string())
}

pub fn build_image_item(uploaded: &UploadedFileInfo) -> Result<MessageItem> {
    Ok(MessageItem {
        kind: Some(MessageItemType::Image),
        image_item: Some(crate::protocol::types::ImageItem {
            media: Some(uploaded.to_cdn_media()?),
            mid_size: Some(uploaded.file_size_ciphertext),
            ..Default::default()
        }),
        ..Default::default()
    })
}

pub fn build_video_item(uploaded: &UploadedFileInfo) -> Result<MessageItem> {
    Ok(MessageItem {
        kind: Some(MessageItemType::Video),
        video_item: Some(crate::protocol::types::VideoItem {
            media: Some(uploaded.to_cdn_media()?),
            video_size: Some(uploaded.file_size_ciphertext),
            ..Default::default()
        }),
        ..Default::default()
    })
}

pub fn build_file_item(uploaded: &UploadedFileInfo, file_name: &str) -> Result<MessageItem> {
    Ok(MessageItem {
        kind: Some(MessageItemType::File),
        file_item: Some(crate::protocol::types::FileItem {
            media: Some(uploaded.to_cdn_media()?),
            file_name: Some(file_name.to_string()),
            len: Some(uploaded.file_size.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    })
}

pub fn select_upload_media_type(path: &Path) -> UploadMediaType {
    let mime = mime_kind(path).unwrap_or_else(|| "application/octet-stream".to_string());
    if mime.starts_with("video/") {
        UploadMediaType::Video
    } else if mime.starts_with("image/") {
        UploadMediaType::Image
    } else {
        UploadMediaType::File
    }
}

fn extension_from_url_or_content_type(url: &str, content_type: Option<&str>) -> Option<String> {
    if let Some(extension) = content_type.and_then(extension_from_content_type) {
        return Some(extension.to_string());
    }
    Path::new(url)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| match ext {
            "jpeg" => "jpg".to_string(),
            other => other.to_string(),
        })
}

fn extension_from_content_type(content_type: &str) -> Option<&'static str> {
    match content_type {
        value if value.starts_with("image/png") => Some("png"),
        value if value.starts_with("image/jpeg") => Some("jpg"),
        value if value.starts_with("video/mp4") => Some("mp4"),
        _ => None,
    }
}

fn inbound_extension(media: &InboundMedia) -> String {
    media
        .mime
        .as_deref()
        .and_then(inbound_extension_from_mime)
        .or_else(|| extension_from_file_name(media.file_name.as_deref()))
        .unwrap_or_else(|| default_inbound_extension(media.kind).to_string())
}

async fn write_inbound_media_to_dir(
    dir: &Path,
    media: &InboundMedia,
    bytes: &[u8],
) -> Result<PathBuf> {
    tokio::fs::create_dir_all(dir).await?;
    let file_stem = inbound_file_stem(media);
    let file_name = format!(
        "{}-{}.{}",
        file_stem,
        uuid::Uuid::new_v4().simple(),
        inbound_extension(media)
    );
    let file_path = dir.join(file_name);
    tokio::fs::write(&file_path, bytes).await?;
    Ok(file_path)
}

fn default_inbound_temp_dir() -> PathBuf {
    std::env::temp_dir()
        .join("weixin-claw-sdk")
        .join("inbound-media")
}

fn stored_media_id(file_path: &Path) -> String {
    file_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("stored-media")
        .to_string()
}

fn inbound_extension_from_mime(mime: &str) -> Option<String> {
    if let Some(extension) = extension_from_content_type(mime) {
        return Some(extension.to_string());
    }
    if mime.starts_with("audio/") {
        return Some(audio_extension_from_mime(mime).to_string());
    }
    if mime == "application/octet-stream" {
        return Some("bin".to_string());
    }
    None
}

fn audio_extension_from_mime(mime: &str) -> &'static str {
    match mime {
        "audio/wav" => "wav",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        _ => "bin",
    }
}

fn extension_from_file_name(file_name: Option<&str>) -> Option<String> {
    file_name
        .and_then(|name| Path::new(name).extension().and_then(|ext| ext.to_str()))
        .map(ToString::to_string)
}

fn default_inbound_extension(kind: InboundMediaKind) -> &'static str {
    match kind {
        InboundMediaKind::Image => "png",
        InboundMediaKind::Video => "mp4",
        InboundMediaKind::File | InboundMediaKind::Voice => "bin",
    }
}

fn inbound_file_stem(media: &InboundMedia) -> String {
    media
        .file_name
        .as_deref()
        .and_then(|name| Path::new(name).file_stem())
        .and_then(|stem| stem.to_str())
        .filter(|value| !value.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_inbound_file_stem(media.kind).to_string())
}

fn default_inbound_file_stem(kind: InboundMediaKind) -> &'static str {
    match kind {
        InboundMediaKind::Image => "image",
        InboundMediaKind::Video => "video",
        InboundMediaKind::File => "file",
        InboundMediaKind::Voice => "voice",
    }
}

fn resolve_inbound_download_url(
    cdn_base_url: &str,
    selected: &SelectedInboundMedia,
) -> Result<String> {
    if let Some(full_url) = selected
        .download
        .full_url
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        return Ok(full_url.to_string());
    }
    let encrypted_query_param = selected
        .download
        .encrypt_query_param
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| Error::InvalidResponse("missing inbound media download URL".to_string()))?;
    build_cdn_download_url(cdn_base_url, encrypted_query_param)
}

fn hex_to_bytes(input: &str) -> Result<Vec<u8>> {
    let input = input.trim();
    if input.len() % 2 != 0 {
        return Err(Error::InvalidInput(
            "hex input length must be even".to_string(),
        ));
    }
    let mut bytes = Vec::with_capacity(input.len() / 2);
    for chunk in input.as_bytes().chunks(2) {
        let text = std::str::from_utf8(chunk)
            .map_err(|err| Error::InvalidInput(format!("invalid hex input: {err}")))?;
        let value = u8::from_str_radix(text, 16)
            .map_err(|err| Error::InvalidInput(format!("invalid hex input: {err}")))?;
        bytes.push(value);
    }
    Ok(bytes)
}

fn bytes_to_hex(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for byte in input {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
