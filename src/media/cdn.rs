use aes::Aes128;
use base64::Engine;
use cipher::block_padding::Pkcs7;
use cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit};
use ecb::{Decryptor, Encryptor};
use reqwest::StatusCode;

use crate::error::{Error, Result};
use crate::protocol::api::is_retryable_status;

const UPLOAD_MAX_RETRIES: usize = 3;

type Aes128EcbEnc = Encryptor<Aes128>;
type Aes128EcbDec = Decryptor<Aes128>;

pub fn encrypt_aes_ecb(plaintext: &[u8], key: [u8; 16]) -> Vec<u8> {
    Aes128EcbEnc::new(&key.into()).encrypt_padded_vec_mut::<Pkcs7>(plaintext)
}

pub fn decrypt_aes_ecb(ciphertext: &[u8], key: [u8; 16]) -> Result<Vec<u8>> {
    Aes128EcbDec::new(&key.into())
        .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
        .map_err(|err| Error::InvalidInput(format!("failed to decrypt CDN payload: {err}")))
}

pub fn aes_ecb_padded_size(plaintext_size: u64) -> u64 {
    ((plaintext_size + 16) / 16) * 16
}

pub fn build_cdn_upload_url(
    cdn_base_url: &str,
    upload_param: &str,
    filekey: &str,
) -> Result<String> {
    build_cdn_url(
        cdn_base_url,
        "upload",
        [
            ("encrypted_query_param", upload_param),
            ("filekey", filekey),
        ],
    )
}

pub fn build_cdn_download_url(cdn_base_url: &str, encrypted_query_param: &str) -> Result<String> {
    build_cdn_url(
        cdn_base_url,
        "download",
        [("encrypted_query_param", encrypted_query_param)],
    )
}

pub fn parse_inbound_aes_key(encoded_key: &str, is_hex_literal: bool) -> Result<[u8; 16]> {
    if is_hex_literal {
        return parse_hex_key(encoded_key);
    }

    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded_key)
        .map_err(|err| Error::InvalidInput(format!("invalid base64 aes key: {err}")))?;
    match decoded.len() {
        16 => decoded
            .try_into()
            .map_err(|_| Error::InvalidInput("invalid 16-byte aes key".to_string())),
        32 if decoded.iter().all(|byte| byte.is_ascii_hexdigit()) => {
            let text = std::str::from_utf8(&decoded)
                .map_err(|err| Error::InvalidInput(format!("invalid ascii aes key: {err}")))?;
            parse_hex_key(text)
        }
        other => Err(Error::InvalidInput(format!(
            "unsupported inbound aes key length: {other}"
        ))),
    }
}

pub async fn download_cdn_payload(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let response = client.get(url).send().await?;
    if !response.status().is_success() {
        return Err(read_cdn_http_error_with_label("cdnDownload", response).await);
    }
    Ok(response.bytes().await?.to_vec())
}

pub async fn upload_buffer_to_cdn(
    client: &reqwest::Client,
    plaintext: &[u8],
    upload_full_url: Option<&str>,
    upload_param: Option<&str>,
    filekey: &str,
    cdn_base_url: &str,
    aeskey: [u8; 16],
) -> Result<String> {
    let ciphertext = encrypt_aes_ecb(plaintext, aeskey);
    let url = resolve_upload_url(upload_full_url, upload_param, filekey, cdn_base_url)?;

    let mut last_error: Option<Error> = None;
    for _attempt in 1..=UPLOAD_MAX_RETRIES {
        let response = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(ciphertext.clone())
            .send()
            .await;

        match response {
            Ok(response) if response.status() == StatusCode::OK => {
                if let Some(header) = response
                    .headers()
                    .get("x-encrypted-param")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned)
                {
                    return Ok(header);
                }
                last_error = Some(Error::InvalidResponse(
                    "CDN upload response missing x-encrypted-param header".to_string(),
                ));
            }
            Ok(response) if response.status().is_client_error() => {
                return Err(read_cdn_http_error(response).await);
            }
            Ok(response) => {
                let status = response.status();
                last_error = Some(read_cdn_http_error(response).await);
                if !is_retryable_status(status) {
                    break;
                }
            }
            Err(err) => {
                last_error = Some(Error::Request(err));
            }
        }
    }

    Err(last_error
        .unwrap_or_else(|| Error::InvalidResponse("CDN upload failed after retries".to_string())))
}

fn resolve_upload_url(
    upload_full_url: Option<&str>,
    upload_param: Option<&str>,
    filekey: &str,
    cdn_base_url: &str,
) -> Result<String> {
    if let Some(full_url) = upload_full_url.filter(|value| !value.trim().is_empty()) {
        return Ok(full_url.to_string());
    }
    if let Some(upload_param) = upload_param {
        return build_cdn_upload_url(cdn_base_url, upload_param, filekey);
    }
    Err(Error::InvalidResponse(
        "CDN upload URL missing (need upload_full_url or upload_param)".to_string(),
    ))
}

fn build_cdn_url<const N: usize>(
    cdn_base_url: &str,
    endpoint: &str,
    params: [(&str, &str); N],
) -> Result<String> {
    let base = format!("{}/{endpoint}", cdn_base_url.trim_end_matches('/'));
    let url = reqwest::Url::parse_with_params(&base, params)?;
    Ok(url.to_string())
}

async fn read_cdn_http_error(response: reqwest::Response) -> Error {
    read_cdn_http_error_with_label("cdnUpload", response).await
}

async fn read_cdn_http_error_with_label(label: &'static str, response: reqwest::Response) -> Error {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Error::HttpStatus {
        label,
        status: status.as_u16(),
        body,
    }
}

fn parse_hex_key(input: &str) -> Result<[u8; 16]> {
    let input = input.trim();
    if input.len() != 32 {
        return Err(Error::InvalidInput(format!(
            "hex aes key must be 32 chars, got {}",
            input.len()
        )));
    }
    let mut bytes = [0u8; 16];
    for (index, chunk) in input.as_bytes().chunks(2).enumerate() {
        let text = std::str::from_utf8(chunk)
            .map_err(|err| Error::InvalidInput(format!("invalid hex aes key: {err}")))?;
        bytes[index] = u8::from_str_radix(text, 16)
            .map_err(|err| Error::InvalidInput(format!("invalid hex aes key: {err}")))?;
    }
    Ok(bytes)
}
