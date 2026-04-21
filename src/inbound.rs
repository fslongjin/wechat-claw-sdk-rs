use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use mime_guess::MimeGuess;

use crate::error::Result;
use crate::protocol::types::{MessageItem, MessageItemType, WeixinMessage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundMediaKind {
    Image,
    Video,
    File,
    Voice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundMediaSource {
    Message,
    Reference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundMediaRole {
    Primary,
    Additional,
    Quoted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundMediaAesKeySource {
    MediaAesKey,
    ImageItemAesKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundCdnRef {
    pub encrypt_query_param: Option<String>,
    pub full_url: Option<String>,
    pub aes_key_source: Option<InboundMediaAesKeySource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundMediaPayload {
    Memory(Arc<[u8]>),
    TempFile(PathBuf),
    Stored { id: String, path: Option<PathBuf> },
    Deferred,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMedia {
    pub kind: InboundMediaKind,
    pub source: InboundMediaSource,
    pub role: InboundMediaRole,
    pub file_name: Option<String>,
    pub mime: Option<String>,
    pub cdn_ref: InboundCdnRef,
    pub payload: InboundMediaPayload,
}

impl InboundMedia {
    pub fn is_primary(&self) -> bool {
        self.role == InboundMediaRole::Primary
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundMediaPolicy {
    Memory,
    Temp { dir: Option<PathBuf> },
    Directory(PathBuf),
    SkipDownload,
}

impl Default for InboundMediaPolicy {
    fn default() -> Self {
        Self::Memory
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMediaHandleRequest {
    pub account_id: String,
    pub message_id: Option<i64>,
    pub media_index: usize,
    pub media: InboundMedia,
    pub bytes: Arc<[u8]>,
}

pub type InboundMediaHandlerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<InboundMediaPayload>> + Send + 'a>>;

pub trait InboundMediaHandler: Send + Sync {
    fn handle_media<'a>(
        &'a self,
        request: InboundMediaHandleRequest,
    ) -> InboundMediaHandlerFuture<'a>;
}

pub fn shared_inbound_media_handler<T>(handler: T) -> Arc<dyn InboundMediaHandler>
where
    T: InboundMediaHandler + 'static,
{
    Arc::new(handler)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InboundNormalization {
    pub body: String,
    pub media: Vec<SelectedInboundMedia>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedInboundMedia {
    pub media: InboundMedia,
    pub download: MediaDownloadSpec,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MediaDownloadSpec {
    pub encrypt_query_param: Option<String>,
    pub full_url: Option<String>,
    pub aes_key: Option<String>,
    pub aes_key_source: Option<InboundMediaAesKeySource>,
    pub plaintext: bool,
}

pub(crate) fn normalize_inbound_message(message: &WeixinMessage) -> InboundNormalization {
    InboundNormalization {
        body: extract_inbound_body(&message.item_list),
        media: collect_inbound_media_candidates(message),
    }
}

pub(crate) fn extract_inbound_body(items: &[MessageItem]) -> String {
    items
        .iter()
        .find_map(message_body_from_item)
        .unwrap_or_default()
}

pub(crate) fn collect_inbound_media_candidates(
    message: &WeixinMessage,
) -> Vec<SelectedInboundMedia> {
    let mut candidates = Vec::new();
    for item in &message.item_list {
        if let Some(candidate) = media_candidate_from_item(item, InboundMediaSource::Message) {
            candidates.push(candidate);
        }
        if let Some(reference_item) = item
            .ref_msg
            .as_ref()
            .and_then(|reference| reference.message_item.as_deref())
        {
            if let Some(candidate) =
                media_candidate_from_item(reference_item, InboundMediaSource::Reference)
            {
                candidates.push(candidate);
            }
        }
    }
    assign_media_roles(&mut candidates);
    candidates
}

fn assign_media_roles(candidates: &mut [SelectedInboundMedia]) {
    let Some(primary_index) = primary_media_index(candidates) else {
        return;
    };
    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.media.role = if index == primary_index {
            InboundMediaRole::Primary
        } else {
            default_media_role(candidate.media.source)
        };
    }
}

fn primary_media_index(candidates: &[SelectedInboundMedia]) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .min_by_key(|(index, candidate)| primary_media_rank(*index, &candidate.media))
        .map(|(index, _)| index)
}

fn primary_media_rank(index: usize, media: &InboundMedia) -> (u8, u8, usize) {
    let source_rank = match media.source {
        InboundMediaSource::Message => 0,
        InboundMediaSource::Reference => 1,
    };
    let kind_rank = match media.kind {
        InboundMediaKind::Image => 0,
        InboundMediaKind::Video => 1,
        InboundMediaKind::File => 2,
        InboundMediaKind::Voice => 3,
    };
    (source_rank, kind_rank, index)
}

fn message_body_from_item(item: &MessageItem) -> Option<String> {
    text_body_from_item(item).or_else(|| voice_body_from_item(item))
}

fn text_body_from_item(item: &MessageItem) -> Option<String> {
    if item.kind != Some(MessageItemType::Text) {
        return None;
    }
    let text = item.text_item.as_ref()?.text.clone()?;
    match reference_prefix(item) {
        Some(prefix) => Some(format!("{prefix}\n{text}")),
        None => Some(text),
    }
}

fn voice_body_from_item(item: &MessageItem) -> Option<String> {
    if item.kind != Some(MessageItemType::Voice) {
        return None;
    }
    item.voice_item.as_ref()?.text.clone()
}

fn reference_prefix(item: &MessageItem) -> Option<String> {
    let reference = item.ref_msg.as_ref()?;
    if reference.message_item.as_deref().is_some_and(is_media_item) {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(title) = reference.title.as_deref() {
        parts.push(title.to_string());
    }
    if let Some(message_item) = reference.message_item.as_deref() {
        let nested = extract_inbound_body(std::slice::from_ref(message_item));
        if !nested.is_empty() {
            parts.push(nested);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("[引用: {}]", parts.join(" | ")))
    }
}

fn media_candidate_from_item(
    item: &MessageItem,
    source: InboundMediaSource,
) -> Option<SelectedInboundMedia> {
    match inferred_media_kind(item)? {
        InboundMediaKind::Image => image_candidate(item, source),
        InboundMediaKind::Video => video_candidate(item, source),
        InboundMediaKind::File => file_candidate(item, source),
        InboundMediaKind::Voice => voice_candidate(item, source),
    }
}

fn image_candidate(item: &MessageItem, source: InboundMediaSource) -> Option<SelectedInboundMedia> {
    let image = item.image_item.as_ref()?;
    let media = image.media.as_ref()?;
    let aes_key_source = if has_non_blank_value(image.aeskey.as_deref()) {
        Some(InboundMediaAesKeySource::ImageItemAesKey)
    } else {
        media_aes_key_source(media.aes_key.as_deref())
    };
    let aes_key = match aes_key_source {
        Some(InboundMediaAesKeySource::ImageItemAesKey) => image.aeskey.clone(),
        Some(InboundMediaAesKeySource::MediaAesKey) => media.aes_key.clone(),
        None => None,
    };
    Some(build_selected_media(
        InboundMediaKind::Image,
        source,
        None,
        Some("image/*".to_string()),
        media.encrypt_query_param.clone(),
        media.full_url.clone(),
        aes_key,
        aes_key_source,
        aes_key_source.is_none(),
    ))
}

fn video_candidate(item: &MessageItem, source: InboundMediaSource) -> Option<SelectedInboundMedia> {
    let video = item.video_item.as_ref()?;
    let media = video.media.as_ref()?;
    Some(build_selected_media(
        InboundMediaKind::Video,
        source,
        None,
        Some("video/mp4".to_string()),
        media.encrypt_query_param.clone(),
        media.full_url.clone(),
        media.aes_key.clone(),
        media_aes_key_source(media.aes_key.as_deref()),
        false,
    ))
}

fn file_candidate(item: &MessageItem, source: InboundMediaSource) -> Option<SelectedInboundMedia> {
    let file = item.file_item.as_ref()?;
    let media = file.media.as_ref()?;
    let file_name = file.file_name.clone();
    let mime = file_name
        .as_deref()
        .map(infer_file_mime)
        .unwrap_or_else(|| "application/octet-stream".to_string());
    Some(build_selected_media(
        InboundMediaKind::File,
        source,
        file_name,
        Some(mime),
        media.encrypt_query_param.clone(),
        media.full_url.clone(),
        media.aes_key.clone(),
        media_aes_key_source(media.aes_key.as_deref()),
        false,
    ))
}

fn voice_candidate(item: &MessageItem, source: InboundMediaSource) -> Option<SelectedInboundMedia> {
    let voice = item.voice_item.as_ref()?;
    let media = voice.media.as_ref()?;
    Some(build_selected_media(
        InboundMediaKind::Voice,
        source,
        None,
        Some("audio/*".to_string()),
        media.encrypt_query_param.clone(),
        media.full_url.clone(),
        media.aes_key.clone(),
        media_aes_key_source(media.aes_key.as_deref()),
        false,
    ))
}

fn build_selected_media(
    kind: InboundMediaKind,
    source: InboundMediaSource,
    file_name: Option<String>,
    mime: Option<String>,
    encrypt_query_param: Option<String>,
    full_url: Option<String>,
    aes_key: Option<String>,
    aes_key_source: Option<InboundMediaAesKeySource>,
    plaintext: bool,
) -> SelectedInboundMedia {
    SelectedInboundMedia {
        media: InboundMedia {
            kind,
            source,
            role: default_media_role(source),
            file_name,
            mime,
            cdn_ref: InboundCdnRef {
                encrypt_query_param: encrypt_query_param.clone(),
                full_url: full_url.clone(),
                aes_key_source,
            },
            payload: InboundMediaPayload::Deferred,
        },
        download: MediaDownloadSpec {
            encrypt_query_param,
            full_url,
            aes_key,
            aes_key_source,
            plaintext,
        },
    }
}

fn default_media_role(source: InboundMediaSource) -> InboundMediaRole {
    match source {
        InboundMediaSource::Message => InboundMediaRole::Additional,
        InboundMediaSource::Reference => InboundMediaRole::Quoted,
    }
}

fn media_aes_key_source(aes_key: Option<&str>) -> Option<InboundMediaAesKeySource> {
    has_non_blank_value(aes_key).then_some(InboundMediaAesKeySource::MediaAesKey)
}

fn has_non_blank_value(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

fn infer_file_mime(file_name: &str) -> String {
    MimeGuess::from_path(Path::new(file_name))
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

fn inferred_media_kind(item: &MessageItem) -> Option<InboundMediaKind> {
    match item.kind {
        Some(MessageItemType::Image) => Some(InboundMediaKind::Image),
        Some(MessageItemType::Video) => Some(InboundMediaKind::Video),
        Some(MessageItemType::File) => Some(InboundMediaKind::File),
        Some(MessageItemType::Voice) => Some(InboundMediaKind::Voice),
        Some(MessageItemType::Text) => None,
        Some(MessageItemType::None) | None => media_kind_from_fields(item),
    }
}

fn media_kind_from_fields(item: &MessageItem) -> Option<InboundMediaKind> {
    if item.image_item.is_some() {
        Some(InboundMediaKind::Image)
    } else if item.video_item.is_some() {
        Some(InboundMediaKind::Video)
    } else if item.file_item.is_some() {
        Some(InboundMediaKind::File)
    } else if item.voice_item.is_some() {
        Some(InboundMediaKind::Voice)
    } else {
        None
    }
}

fn is_media_item(item: &MessageItem) -> bool {
    inferred_media_kind(item).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::types::{CDNMedia, FileItem, ImageItem, RefMessage, TextItem, VoiceItem};

    fn text_item(text: &str) -> MessageItem {
        MessageItem {
            kind: Some(MessageItemType::Text),
            text_item: Some(TextItem {
                text: Some(text.to_string()),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn extract_body_skips_media_reference_prefix_even_with_title() {
        let item = MessageItem {
            kind: Some(MessageItemType::Text),
            text_item: Some(TextItem {
                text: Some("reply".to_string()),
            }),
            ref_msg: Some(RefMessage {
                title: Some("quoted image".to_string()),
                message_item: Some(Box::new(MessageItem {
                    kind: Some(MessageItemType::Image),
                    ..Default::default()
                })),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(extract_inbound_body(&[item]), "reply");
    }

    #[test]
    fn extract_body_skips_media_reference_prefix_when_kind_missing() {
        let item = MessageItem {
            kind: Some(MessageItemType::Text),
            text_item: Some(TextItem {
                text: Some("reply".to_string()),
            }),
            ref_msg: Some(RefMessage {
                title: Some("quoted image".to_string()),
                message_item: Some(Box::new(MessageItem {
                    image_item: Some(ImageItem {
                        media: Some(CDNMedia {
                            full_url: Some("https://example.com/ref.png".to_string()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                })),
            }),
            ..Default::default()
        };
        assert_eq!(extract_inbound_body(&[item]), "reply");
    }

    #[test]
    fn extract_body_keeps_text_reference_prefix() {
        let item = MessageItem {
            kind: Some(MessageItemType::Text),
            text_item: Some(TextItem {
                text: Some("reply".to_string()),
            }),
            ref_msg: Some(RefMessage {
                title: Some("Author".to_string()),
                message_item: Some(Box::new(text_item("quoted"))),
            }),
            ..Default::default()
        };
        assert_eq!(
            extract_inbound_body(&[item]),
            "[引用: Author | quoted]\nreply"
        );
    }

    #[test]
    fn collect_media_detects_reference_file_when_kind_missing() {
        let message = WeixinMessage {
            item_list: vec![MessageItem {
                kind: Some(MessageItemType::Text),
                text_item: Some(TextItem {
                    text: Some("reply".to_string()),
                }),
                ref_msg: Some(RefMessage {
                    title: Some("quoted file".to_string()),
                    message_item: Some(Box::new(MessageItem {
                        file_item: Some(FileItem {
                            file_name: Some("demo.pdf".to_string()),
                            media: Some(CDNMedia {
                                full_url: Some("https://example.com/demo.pdf".to_string()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };

        let media = collect_inbound_media_candidates(&message);
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].media.kind, InboundMediaKind::File);
        assert_eq!(media[0].media.source, InboundMediaSource::Reference);
        assert_eq!(media[0].media.file_name.as_deref(), Some("demo.pdf"));
    }

    #[test]
    fn collect_media_marks_direct_media_as_primary_over_reference() {
        let message = WeixinMessage {
            item_list: vec![
                MessageItem {
                    kind: Some(MessageItemType::Text),
                    text_item: Some(TextItem {
                        text: Some("reply".to_string()),
                    }),
                    ref_msg: Some(RefMessage {
                        message_item: Some(Box::new(MessageItem {
                            kind: Some(MessageItemType::Image),
                            image_item: Some(ImageItem {
                                media: Some(CDNMedia {
                                    full_url: Some("https://example.com/ref.png".to_string()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                MessageItem {
                    kind: Some(MessageItemType::Voice),
                    voice_item: Some(VoiceItem {
                        media: Some(CDNMedia {
                            full_url: Some("https://example.com/voice.silk".to_string()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let media = collect_inbound_media_candidates(&message);
        assert_eq!(media.len(), 2);
        assert_eq!(media[0].media.source, InboundMediaSource::Reference);
        assert_eq!(media[0].media.role, InboundMediaRole::Quoted);
        assert_eq!(media[1].media.source, InboundMediaSource::Message);
        assert_eq!(media[1].media.role, InboundMediaRole::Primary);
    }
}
