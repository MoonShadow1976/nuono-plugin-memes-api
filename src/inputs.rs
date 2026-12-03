//! 入站图片、回复图片、@ 用户和发送者头像的收集。
//!
//! 所有图片最终都通过宿主的多平台媒体接口读取，不直接拼各平台下载地址。

use nuono_plugin::Value;
use nuono_plugin::domain::{DomainEventKind, IdentityKind, IdentityRef, MessageSegment};
use nuono_plugin::media::MAX_IMAGE_BYTES;
use nuono_plugin::tracing;
use nuono_plugin::{Bot, Event, MessageLookup, PluginContext, UserAvatar, UserAvatarRequest};

use crate::api::ImageInput;

/// 当前消息里的图片源。
pub(crate) fn current_image_sources(event: &Event<'_>) -> Vec<String> {
    let mut sources = Vec::new();
    if let Some(domain) = event.domain_event()
        && let DomainEventKind::Message(message) = &domain.kind
    {
        for segment in &message.segments {
            if let MessageSegment::Image { source, .. } = segment {
                let value = source.as_str().trim();
                if !value.is_empty() {
                    sources.push(value.to_string());
                }
            }
        }
    }

    if sources.is_empty()
        && let Some(segments) = event.message().and_then(Value::as_array)
    {
        for segment in segments {
            if segment.get("type").and_then(Value::as_str) != Some("image") {
                continue;
            }
            let data = segment.get("data");
            let value = data
                .and_then(|data| data.get("file"))
                .and_then(Value::as_str)
                .or_else(|| {
                    data.and_then(|data| data.get("url"))
                        .and_then(Value::as_str)
                });
            if let Some(value) = value {
                let value = value.trim();
                if !value.is_empty() {
                    sources.push(value.to_string());
                }
            }
        }
    }
    sources
}

/// QQ 官方引用消息（message_type=103）里的被引用图片。
///
/// 群聊/单聊事件在 `msg_elements[*].attachments` 中携带被引用附件，
/// 这里递归读取所有图片 URL；没有附件时返回空，由调用方回退到头像。
pub(crate) fn quoted_image_sources(event: &Event<'_>) -> Vec<String> {
    let mut sources = Vec::new();
    let raw = event.raw();
    let source = raw.get("raw").unwrap_or(raw);
    if let Some(elements) = source.get("msg_elements") {
        collect_quoted_images(elements, &mut sources, 0);
    }
    sources.sort();
    sources.dedup();
    sources
}

fn collect_quoted_images(value: &Value, sources: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    let elements = match value {
        Value::Array(elements) => elements.as_slice(),
        Value::Object(_) => std::slice::from_ref(value),
        _ => return,
    };
    for element in elements {
        if let Some(attachments) = element.get("attachments").and_then(Value::as_array) {
            for attachment in attachments {
                let content_type = attachment
                    .get("content_type")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !content_type.starts_with("image/") {
                    continue;
                }
                if let Some(url) = attachment.get("url").and_then(Value::as_str) {
                    let url = url.trim();
                    if !url.is_empty() {
                        sources.push(url.to_string());
                    }
                }
            }
        }
        if let Some(nested) = element.get("msg_elements") {
            collect_quoted_images(nested, sources, depth + 1);
        }
    }
}

/// 按「引用/回复图片 > 当前消息图片」组装，最后才由调用方追加头像。
pub(crate) async fn ordered_image_sources(
    bot: &Bot,
    event: &Event<'_>,
    allow_reply: bool,
    allow_message: bool,
) -> std::result::Result<Vec<String>, String> {
    let mut sources = Vec::new();
    if allow_reply {
        sources.extend(quoted_image_sources(event));
        sources.extend(reply_image_sources(bot, event).await?);
    }
    if allow_message {
        sources.extend(current_image_sources(event));
    }
    let mut seen = std::collections::HashSet::new();
    sources.retain(|source| seen.insert(source.clone()));
    Ok(sources)
}

/// 当前消息引用的被回复消息 ID。
pub(crate) fn reply_message_id(event: &Event<'_>) -> Option<String> {
    if let Some(domain) = event.domain_event()
        && let DomainEventKind::Message(message) = &domain.kind
    {
        for segment in &message.segments {
            if let MessageSegment::Reply { message_id, .. } = segment {
                return Some(message_id.as_str().to_string());
            }
        }
    }
    if let Some(segments) = event.message().and_then(Value::as_array) {
        for segment in segments {
            if segment.get("type").and_then(Value::as_str) != Some("reply") {
                continue;
            }
            if let Some(id) = segment
                .get("data")
                .and_then(|data| data.get("id"))
                .and_then(Value::as_str)
            {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// 读取被回复消息里的图片。
///
/// 统一走宿主 SDK 的跨平台消息反查；平台明确不支持反查时静默返回空，
/// 由当前消息图片或头像补位，不把“不支持”当成失败。
pub(crate) async fn reply_image_sources(
    bot: &Bot,
    event: &Event<'_>,
) -> std::result::Result<Vec<String>, String> {
    let Some(message_id) = reply_message_id(event) else {
        return Ok(Vec::new());
    };
    let Some(route) = event.route() else {
        return Err("事件缺少机器人路由，无法读取回复图片".to_string());
    };
    let lookup = bot
        .get_message(&route, &message_id)
        .await
        .map_err(|error| format!("读取回复消息失败：{error}"))?;
    let MessageLookup::Available(message) = lookup else {
        return Ok(Vec::new());
    };
    let mut sources = image_sources_from_segments(&message.segments);
    if sources.is_empty() {
        sources = image_sources_from_value(&message.raw);
    }
    Ok(sources)
}

fn image_sources_from_segments(segments: &[MessageSegment]) -> Vec<String> {
    let mut sources = Vec::new();
    for segment in segments {
        if let MessageSegment::Image { source, .. } = segment {
            let value = source.as_str().trim();
            if !value.is_empty() {
                sources.push(value.to_string());
            }
        }
    }
    sources
}

/// 当前消息里 @ 到的用户身份。使用发送者相同的平台、scheme 和 namespace。
pub(crate) fn mentioned_identities(event: &Event<'_>) -> Vec<IdentityRef> {
    let Some(actor) = event.domain_event().and_then(|event| event.actor.as_ref()) else {
        return Vec::new();
    };
    let mut identities = Vec::new();

    if let Some(domain) = event.domain_event()
        && let DomainEventKind::Message(message) = &domain.kind
    {
        for segment in &message.segments {
            if let MessageSegment::At { user_id } = segment
                && user_id != actor.value().as_str()
                && let Some(identity) = identity_like(actor, user_id)
            {
                identities.push(identity);
            }
        }
    }

    if identities.is_empty()
        && let Some(segments) = event.message().and_then(Value::as_array)
    {
        for segment in segments {
            let kind = segment.get("type").and_then(Value::as_str);
            if !matches!(kind, Some("at") | Some("mention")) {
                continue;
            }
            let data = segment.get("data");
            let value = data
                .and_then(|data| data.get("qq"))
                .and_then(Value::as_str)
                .or_else(|| {
                    data.and_then(|data| data.get("user_id"))
                        .and_then(Value::as_str)
                });
            if let Some(value) = value
                && value != actor.value().as_str()
                && let Some(identity) = identity_like(actor, value)
            {
                identities.push(identity);
            }
        }
    }
    identities
}

/// 发送者身份，用于“自己”和头像补位。
pub(crate) fn self_identity(event: &Event<'_>) -> Option<IdentityRef> {
    event
        .domain_event()
        .and_then(|event| event.actor.clone())
        .filter(|actor| *actor.kind() == IdentityKind::User)
}

/// 通过宿主适配器读取头像；Absent/Unsupported 返回 None，真正的错误返回 Err。
pub(crate) async fn read_avatar(
    bot: &Bot,
    event: &Event<'_>,
    context: &PluginContext,
    identity: &IdentityRef,
) -> std::result::Result<Option<Vec<u8>>, String> {
    let route = event
        .route()
        .ok_or_else(|| "事件缺少机器人路由，无法读取头像".to_string())?;
    let request = UserAvatarRequest {
        identity: identity.clone(),
        size: 256,
        max_bytes: MAX_IMAGE_BYTES,
        source_hint: None,
    };
    match bot.read_user_avatar(&route, &request, context.http()).await {
        Ok(UserAvatar::Available { image, .. }) => Ok(Some(image.bytes)),
        Ok(_) => Ok(None),
        Err(error) => Err(format!("读取头像失败：{error}")),
    }
}

/// 读取一批图片源为可上传的图片。
pub(crate) async fn read_images(
    bot: &Bot,
    event: &Event<'_>,
    context: &PluginContext,
    sources: &[String],
) -> std::result::Result<Vec<ImageInput>, String> {
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let route = event
        .route()
        .ok_or_else(|| "事件缺少机器人路由，无法读取图片".to_string())?;
    let message_id = event.message_id_str();
    let mut images = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        let bytes = match bot
            .read_inbound_image(
                &route,
                source,
                message_id.as_deref(),
                context.http(),
                MAX_IMAGE_BYTES,
            )
            .await
        {
            Ok(upload) => upload.bytes,
            Err(error) => {
                tracing::warn!(
                    source = %source,
                    error = %error,
                    "读取入站图片失败，尝试直接下载"
                );
                match download_image_direct(context, source).await {
                    Ok(bytes) => bytes,
                    Err(fallback_error) => {
                        return Err(format!(
                            "读取第 {} 张图片失败：{error}；直接下载也失败：{fallback_error}",
                            index + 1
                        ));
                    }
                }
            }
        };
        images.push(ImageInput {
            name: format!("image{}", index + 1),
            data: bytes,
        });
    }
    Ok(images)
}

pub(crate) async fn download_image_direct(
    context: &PluginContext,
    source: &str,
) -> Result<Vec<u8>, String> {
    let source = source.trim().replace("&amp;", "&");
    if !(source.starts_with("http://") || source.starts_with("https://")) {
        return Err("来源不是 http(s) 地址".to_string());
    }
    let response = context
        .http()
        .raw()
        .get(&source)
        .header("User-Agent", "Mozilla/5.0 Nuono-Memes/1.0")
        .send()
        .await
        .map_err(|error| format!("请求失败：{error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    if let Some(length) = response.content_length()
        && length > MAX_IMAGE_BYTES as u64
    {
        return Err("图片超过大小限制".to_string());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("读取响应失败：{error}"))?;
    if bytes.is_empty() {
        return Err("下载结果为空".to_string());
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("图片超过大小限制".to_string());
    }
    Ok(bytes.to_vec())
}

fn identity_like(actor: &IdentityRef, value: &str) -> Option<IdentityRef> {
    IdentityRef::new(
        actor.platform().clone(),
        IdentityKind::User,
        actor.scheme().clone(),
        value,
        actor
            .namespace()
            .map(|namespace| namespace.as_str().to_string()),
    )
    .ok()
}

fn image_sources_from_value(value: &Value) -> Vec<String> {
    let message = value
        .get("message")
        .or_else(|| value.get("data").and_then(|data| data.get("message")));
    if let Some(segments) = message.and_then(Value::as_array) {
        let mut sources = Vec::new();
        for segment in segments {
            if segment.get("type").and_then(Value::as_str) != Some("image") {
                continue;
            }
            let data = segment.get("data");
            let source = data
                .and_then(|data| data.get("file"))
                .and_then(Value::as_str)
                .or_else(|| {
                    data.and_then(|data| data.get("url"))
                        .and_then(Value::as_str)
                });
            if let Some(source) = source {
                let source = source.trim();
                if !source.is_empty() {
                    sources.push(source.to_string());
                }
            }
        }
        if !sources.is_empty() {
            return sources;
        }
    }

    let raw = value
        .get("raw_message")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .get("data")
                .and_then(|data| data.get("raw_message"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    cq_image_sources(raw)
}

fn cq_image_sources(raw: &str) -> Vec<String> {
    let mut sources = Vec::new();
    for chunk in raw.split("[CQ:image,").skip(1) {
        let body = chunk.split(']').next().unwrap_or("");
        let Some(value) = body.split("file=").nth(1) else {
            continue;
        };
        let value = value.split(',').next().unwrap_or("").replace("&#44;", ",");
        if !value.is_empty() {
            sources.push(value);
        }
    }
    sources
}
