//! 入站图片、回复图片、@ 用户和发送者头像的收集。
//!
//! 所有图片最终都通过宿主的多平台媒体接口读取，不直接拼各平台下载地址。

use nuono_plugin::Value;
use nuono_plugin::domain::{
    ConversationRef, DomainEventKind, IdentityKind, IdentityRef, MessageSegment,
};
use nuono_plugin::media::MAX_IMAGE_BYTES;
use nuono_plugin::serde_json::json;
use nuono_plugin::tracing;
use nuono_plugin::{Bot, Event, MessageLookup, PluginContext, UserAvatar, UserAvatarRequest};

use crate::api::ImageInput;

/// 昵称查询是文字兜底，超时就放弃，不能拖慢表情制作。
const NICKNAME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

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

/// 引用消息里的图片：优先读取统一消息体的 `reply` 快照。
///
/// OneBot v11 标准 reply 段通常只有消息 ID，没有图片快照；快照为空时由
/// [`ordered_image_sources`] 通过宿主 `get_message` 反查被引用消息。
pub(crate) fn reply_image_sources(event: &Event<'_>) -> Vec<String> {
    let mut sources = Vec::new();
    if let Some(domain) = event.domain_event()
        && let DomainEventKind::Message(message) = &domain.kind
    {
        for segment in &message.segments {
            if let MessageSegment::Reply { images, .. } = segment {
                for source in images {
                    let value = source.as_str().trim();
                    if !value.is_empty() {
                        sources.push(value.to_string());
                    }
                }
            }
        }
    }
    if sources.is_empty()
        && let Some(segments) = event.message().and_then(Value::as_array)
    {
        for segment in segments {
            if segment.get("type").and_then(Value::as_str) != Some("reply") {
                continue;
            }
            let Some(images) = segment
                .get("data")
                .and_then(|data| data.get("images"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for image in images {
                let value = image.as_str().map(str::to_string).or_else(|| {
                    image
                        .get("url")
                        .or_else(|| image.get("file"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
                if let Some(value) = value {
                    let value = value.trim();
                    if !value.is_empty() {
                        sources.push(value.to_string());
                    }
                }
            }
        }
    }
    sources
}

/// 当前消息引用的被回复消息 ID。
pub(crate) fn reply_message_id(event: &Event<'_>) -> Option<String> {
    if let Some(domain) = event.domain_event()
        && let DomainEventKind::Message(message) = &domain.kind
    {
        for segment in &message.segments {
            if let MessageSegment::Reply { message_id, .. } = segment {
                let value = message_id.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    if let Some(segments) = event.message().and_then(Value::as_array) {
        for segment in segments {
            if segment.get("type").and_then(Value::as_str) != Some("reply") {
                continue;
            }
            if let Some(value) = segment
                .get("data")
                .and_then(|data| data.get("id"))
                .and_then(Value::as_str)
            {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// 按「引用/回复图片 > 当前消息图片」组装，最后才由调用方追加头像。
///
/// 引用快照自带图片时直接使用；快照为空（OneBot v11 的常见情况）时反查被引用
/// 消息，优先拿到机器人自己发出、随后又被用户引用的图片。
pub(crate) async fn ordered_image_sources(
    bot: &Bot,
    event: &Event<'_>,
    allow_reply: bool,
    allow_message: bool,
) -> std::result::Result<Vec<String>, String> {
    let mut sources = Vec::new();
    if allow_reply {
        let snapshot = reply_image_sources(event);
        if !snapshot.is_empty() {
            sources.extend(snapshot);
        } else if reply_message_id(event).is_some() {
            sources.extend(fetched_reply_image_sources(bot, event).await?);
        }
    }
    if allow_message {
        sources.extend(current_image_sources(event));
    }
    let mut seen = std::collections::HashSet::new();
    sources.retain(|source| seen.insert(source.clone()));
    Ok(sources)
}

async fn fetched_reply_image_sources(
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
        .map_err(|error| format!("读取引用消息失败：{error}"))?;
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

/// 从 OneBot `get_msg` 原生响应中兜底提取图片。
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
                .and_then(|data| data.get("url"))
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    data.and_then(|data| data.get("file"))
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

/// 当前消息里 @ 到的用户身份。使用发送者相同的平台、scheme 和 namespace。
///
/// 不把发送者本人或机器人自己算作“被 @ 的人”：OneBot 平台引用消息时，
/// 部分协议端会自动补一个 @ 发送者（引用机器人消息时就是 @ 机器人），
/// 这个 @ 不应该被当成额外的图片头像。
pub(crate) fn mentioned_identities(event: &Event<'_>) -> Vec<IdentityRef> {
    let Some(actor) = event.domain_event().and_then(|event| event.actor.as_ref()) else {
        return Vec::new();
    };
    let bot_id = event
        .domain_event()
        .map(|event| event.bot.account_id.value().as_str().to_string());
    let mut identities = Vec::new();

    if let Some(domain) = event.domain_event()
        && let DomainEventKind::Message(message) = &domain.kind
    {
        for segment in &message.segments {
            if let MessageSegment::At { user_id } = segment
                && user_id != actor.value().as_str()
                && Some(user_id.as_str()) != bot_id.as_deref()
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
                && Some(value) != bot_id.as_deref()
                && let Some(identity) = identity_like(actor, value)
            {
                identities.push(identity);
            }
        }
    }
    identities
}

/// 文本占位里 @ 到的用户 ID：`[at 1111]`、`[CQ:at,qq=1111]` 等。
///
/// 宿主会把非文字消息段投影成 `[...]` 占位；部分协议端的原始文本也用这种
/// 形式表达 @。命令正文里残留的占位需要在取头像和取文字之前识别出来。
pub(crate) fn at_ids_in_text(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor = 0;
    while let Some(start) = text[cursor..].find('[').map(|index| cursor + index) {
        let Some(end) = text[start..].find(']').map(|index| start + index) else {
            break;
        };
        if let Some(id) = at_id_in_placeholder(&text[start + 1..end])
            && !ids.contains(&id)
        {
            ids.push(id);
        }
        cursor = end + 1;
    }
    ids
}

fn at_id_in_placeholder(body: &str) -> Option<String> {
    let body = body.trim();
    if let Some(rest) = strip_prefix_ignore_case(body, "cq:at,") {
        return rest.split(',').find_map(|field| {
            strip_prefix_ignore_case(field.trim(), "qq=")
                .map(|id| unescape_cq(id.trim()))
                .filter(|id| !id.is_empty() && id != "all")
        });
    }
    let rest = strip_prefix_ignore_case(body, "at")?;
    if !rest
        .chars()
        .next()
        .is_some_and(|character| character.is_whitespace() || matches!(character, ':' | ',' | '='))
    {
        return None;
    }
    let id = rest
        .trim_start_matches([':', ',', '=', ' '])
        .split([' ', ',', ':'])
        .next()
        .unwrap_or("")
        .trim();
    (!id.is_empty() && id != "all").then(|| id.to_string())
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

fn unescape_cq(value: &str) -> String {
    value
        .replace("&#44;", ",")
        .replace("&#91;", "[")
        .replace("&#93;", "]")
        .replace("&amp;", "&")
}

/// 文本占位里 @ 到的用户身份；与消息段结果合并后用于取头像。
pub(crate) fn mentioned_identities_in_text(event: &Event<'_>, text: &str) -> Vec<IdentityRef> {
    let Some(actor) = event.domain_event().and_then(|event| event.actor.as_ref()) else {
        return Vec::new();
    };
    let bot_id = event
        .domain_event()
        .map(|event| event.bot.account_id.value().as_str().to_string());
    let mut identities = Vec::new();
    for id in at_ids_in_text(text) {
        if id == actor.value().as_str() || Some(id.as_str()) == bot_id.as_deref() {
            continue;
        }
        if let Some(identity) = identity_like(actor, &id)
            && !identities.contains(&identity)
        {
            identities.push(identity);
        }
    }
    identities
}

/// 消息段里随 @ 一起下发的显示名（部分协议端会在 at 段附带 name/card）。
pub(crate) fn mention_display_names(event: &Event<'_>) -> Vec<(String, String)> {
    let Some(segments) = event.message().and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut names: Vec<(String, String)> = Vec::new();
    for segment in segments {
        let kind = segment.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("at") | Some("mention")) {
            continue;
        }
        let Some(data) = segment.get("data") else {
            continue;
        };
        let Some(id) = at_segment_id(data) else {
            continue;
        };
        for key in ["name", "nickname", "card", "display_name", "text"] {
            let Some(raw) = data.get(key).and_then(Value::as_str) else {
                continue;
            };
            let name = raw.trim().trim_start_matches('@').trim();
            if !name.is_empty() && name != id && !names.iter().any(|(cached, _)| cached == &id) {
                names.push((id.clone(), name.to_string()));
                break;
            }
        }
    }
    names
}

fn at_segment_id(data: &Value) -> Option<String> {
    data.get("qq")
        .or_else(|| data.get("user_id"))
        .and_then(|value| match value {
            Value::String(value) => Some(value.clone()),
            Value::Number(value) => Some(value.to_string()),
            _ => None,
        })
        .filter(|value| !value.is_empty() && value != "all")
}

/// 读取被 @ 用户的昵称：OneBot 走群成员/陌生人信息接口，其他平台返回 None。
///
/// 只用于文字兜底，失败或超时都返回 None，由调用方回退到发起人昵称。
pub(crate) async fn read_nickname(
    bot: &Bot,
    event: &Event<'_>,
    identity: &IdentityRef,
) -> Option<String> {
    if !event.platform().eq_ignore_ascii_case("onebot") {
        return None;
    }
    let route = event.route()?;
    let user_id = identity.value().as_str().parse::<i64>().ok()?;
    let (action, params) = match group_conversation_id(event) {
        Some(group_id) => (
            "get_group_member_info",
            json!({"group_id": group_id, "user_id": user_id, "no_cache": false}),
        ),
        None => (
            "get_stranger_info",
            json!({"user_id": user_id, "no_cache": false}),
        ),
    };
    let request = json!({ "action": action, "params": params });
    let response = match tokio::time::timeout(NICKNAME_TIMEOUT, bot.call_routed(&route, request))
        .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            tracing::debug!(error = %error, user = %identity.value().as_str(), "读取 @ 用户昵称失败");
            return None;
        }
        Err(_) => {
            tracing::debug!(user = %identity.value().as_str(), "读取 @ 用户昵称超时");
            return None;
        }
    };
    nickname_from_response(&response)
}

fn group_conversation_id(event: &Event<'_>) -> Option<i64> {
    match event.domain_event()?.conversation.as_ref()? {
        ConversationRef::Group { group } => group.value().as_str().parse().ok(),
        _ => None,
    }
}

fn nickname_from_response(value: &Value) -> Option<String> {
    let mut current = value;
    for _ in 0..3 {
        let node = current.as_object()?;
        for key in ["card", "nickname", "name", "display_name"] {
            if let Some(name) = node.get(key).and_then(Value::as_str) {
                let name = name.trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
        current = node.get("data")?;
    }
    None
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
    for source in sources {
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
                        tracing::warn!(
                            source = %source,
                            error = %error,
                            fallback_error = %fallback_error,
                            "直接下载也失败，跳过该图片"
                        );
                        continue;
                    }
                }
            }
        };
        images.push(ImageInput {
            name: format!("image{}", images.len() + 1),
            data: bytes,
        });
    }
    if images.is_empty() {
        tracing::warn!(
            requested = sources.len(),
            "所有入站图片读取失败，交给后续头像/缺图兜底"
        );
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
