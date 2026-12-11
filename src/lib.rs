//! 表情包制作插件（API 版）。
//!
//! 对接 meme-generator 的 HTTP API（Python / Rust 双后端），直接使用服务端已有模板，
//! 不再把表情素材和渲染器打包进插件。参考了 nonebot-plugin-memes-api 与 MemeApp 的
//! 长前缀匹配、参数归一、缺图补头像、标签禁用和帮助流程，但按 Nuono 的命令与配置模型重写。

mod api;
mod args;
mod config;
mod generator;
mod inputs;
mod render;
#[cfg(test)]
mod test_support;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use nuono_plugin::domain::{DomainEventKind, IdentityRef};
use nuono_plugin::prelude::*;
use nuono_plugin::serde_json::json;
use nuono_plugin::tracing;
use nuono_plugin::{
    CommandResult, ImageSource, PluginStatusMetric, PluginStatusRequest, RuntimeMessageTarget,
    SendableMessage,
};

use api::{ApiError, Backend, ImageInput, MemeApi, MemeInfo, build_http};
use config::Config;
use generator::GeneratorManager;

const NAIWA_PNG: &[u8] = include_bytes!("../assets/naiwa.png");

fn fallback_preview_image() -> Vec<u8> {
    if image::load_from_memory(NAIWA_PNG).is_ok() {
        NAIWA_PNG.to_vec()
    } else {
        render::blank_png(8, 8).unwrap_or_default()
    }
}

const HELP: &str = "表情包制作（meme-generator API）
用法：<前缀><关键词/快捷指令> [选项] [文字1 文字2]
前缀由插件设置 command_prefix 决定，默认为空；设置“表情”后可直接发送 表情爱丽丝说 你好。
关键词和文字之间不强制空格，例如 测试你好 也可以命中 测试；多段文字用空格分隔，按模板段数切：1 段保留整句，2 段切第一个空格，依此类推。
选项示例：--expression happy、-e happy；也可省略前缀：对称 上、对称 direction top；-- 之后全按文字
快捷指令可直接使用，例如：爱丽丝说 你好、一直一直、低情商 我饿了 高情商 我也饿了
图片表情：把图片和指令放在同一条消息里发送；支持 @用户、自己、回复图片（包括机器人自己发出的图）。
图片不足时自动用发送者头像补位；完全没有文字时优先用模板默认文字，没有默认文字才用被 @ 用户或命令发起人的昵称兜底；只给了一部分文字会提示还差几段。
消息里的 [图片]、[回复]、[at ID] 等 [ ] 包裹体不会当作文字传入；[at ID] 和真实 @ 一样会读取头像。回复直接发送，不引用用户触发消息；QQ 官方保留被动回复上下文。
后端：api_type 支持 auto / py / rs；Python 与 Rust 版 meme-generator 均可，图片操作仅 Rust 版支持。
发送「表情列表」绘制全部表情总览；「表情帮助」绘制本帮助图；「表情搜索 <词>」查找；「表情详情 <关键词>」查看选项和快捷指令；「表情更新」刷新服务端列表。
「标签列表」绘制标签总览；「禁用标签 <标签1,标签2>」「启用标签 <标签1,标签2>」按标签禁用；「禁用表情 <名称1,名称2>」「启用表情 <名称1,名称2>」单独禁用。多个名称可用逗号或空格分隔。
「启用表情」可以覆盖标签禁用；再次禁用该表情所属的任一标签时，这个覆盖会被取消。
发送「nuono状态」查看插件公开统计：可用表情、今日使用、昨日使用。
发送「图片操作」查看翻转、缩放、裁剪、拼接和 GIF 编辑。";

const RESERVED_COMMANDS: &[&str] = &[
    "表情列表",
    "表情包列表",
    "meme列表",
    "表情包制作",
    "表情详情",
    "meme详情",
    "表情说明",
    "表情示例",
    "查看表情",
    "表情搜索",
    "meme搜索",
    "搜索表情",
    "表情查找",
    "表情查询",
    "随机表情",
    "随机meme",
    "随机表情包",
    "表情更新",
    "刷新表情",
    "禁用标签",
    "禁用表情",
    "禁用单个表情",
    "启用表情",
    "启用单个表情",
    "关闭标签",
    "启用标签",
    "开启标签",
    "标签列表",
    "标签禁用列表",
    "meme更新",
    "重载表情",
    "图片操作",
    "图片工具",
    "表情用法",
    "meme用法",
    "制作帮助",
    "表情帮助",
    "插件帮助",
    "meme帮助",
    "水平翻转",
    "左翻",
    "右翻",
    "竖直翻转",
    "上翻",
    "下翻",
    "旋转",
    "缩放",
    "裁剪",
    "灰度",
    "灰度化",
    "灰度图",
    "黑白",
    "反相",
    "反色",
    "横向拼接",
    "纵向拼接",
    "gif分解",
    "gif合成",
    "gif倒放",
    "倒放",
    "gif变速",
];

const PLUGIN_ID: &str = "nuono-plugin-memes-api";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

struct MemesState {
    context: PluginContext,
    infos: RwLock<Option<Arc<Vec<MemeInfo>>>>,
    backend: RwLock<Option<Backend>>,
    tags: RwLock<TagSettings>,
    usage: RwLock<UsageStats>,
    generator: GeneratorManager,
}

impl MemesState {
    fn new(context: PluginContext) -> Self {
        Self {
            context,
            infos: RwLock::new(None),
            backend: RwLock::new(None),
            tags: RwLock::new(TagSettings::default()),
            usage: RwLock::new(UsageStats::default()),
            generator: GeneratorManager::default(),
        }
    }
}

/// 单日内成功制作表情的次数；按 UTC+08 划分自然日，和宿主状态卡一致。
///
/// 只保存在进程内，不新建数据库；宿主重启后清零。
#[derive(Debug, Default)]
struct UsageStats {
    day: i64,
    today: u64,
    yesterday: u64,
}

impl UsageStats {
    fn roll(&mut self, day: i64) {
        if self.day == day {
            return;
        }
        if self.day != 0 && day == self.day + 1 {
            self.yesterday = self.today;
        } else {
            self.yesterday = 0;
        }
        self.today = 0;
        self.day = day;
    }

    fn record(&mut self) {
        self.roll(current_day());
        self.today = self.today.saturating_add(1);
    }

    fn snapshot(&mut self) -> (u64, u64) {
        self.roll(current_day());
        (self.today, self.yesterday)
    }
}

const STATS_UTC_OFFSET_SECS: u64 = 8 * 3600;

fn current_day() -> i64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    ((seconds + STATS_UTC_OFFSET_SECS) / 86_400) as i64
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
struct TagSettings {
    /// 被禁用的标签（小写保存）。
    #[serde(default)]
    disabled: Vec<String>,
    /// 被单独禁用的表情 key。
    #[serde(default)]
    disabled_keys: Vec<String>,
    /// 在标签被禁用的情况下，仍被管理员单独启用的表情 key。
    ///
    /// 这是标签禁用的例外；再次禁用该表情所属的任一标签时会被清掉。
    #[serde(default)]
    enabled_keys: Vec<String>,
}

impl TagSettings {
    fn is_disabled(&self, tag: &str) -> bool {
        let tag = tag.trim().to_lowercase();
        self.disabled.iter().any(|item| item == &tag)
    }

    fn is_key_disabled(&self, key: &str) -> bool {
        self.disabled_keys.iter().any(|item| item == key)
    }

    fn is_key_enabled(&self, key: &str) -> bool {
        self.enabled_keys.iter().any(|item| item == key)
    }

    fn blocked_tags(&self, info: &MemeInfo) -> Vec<String> {
        info.tags
            .iter()
            .filter(|tag| self.is_disabled(tag))
            .cloned()
            .collect()
    }

    /// 单个表情是否被禁用。单独启用优先于单独禁用和标签禁用。
    fn is_blocked(&self, info: &MemeInfo) -> bool {
        if self.is_key_enabled(&info.key) {
            return false;
        }
        self.is_key_disabled(&info.key) || info.tags.iter().any(|tag| self.is_disabled(tag))
    }
}

#[derive(Default)]
struct Memes {
    state: std::sync::OnceLock<Arc<MemesState>>,
}

impl Memes {
    #[allow(dead_code)]
    fn state(&self) -> &Arc<MemesState> {
        self.state.get().expect("插件尚未挂载")
    }

    #[allow(dead_code)]
    fn context(&self) -> PluginContext {
        self.state().context.clone()
    }
}

tokio::task_local! {
    static SEND_CONTEXT: SendContext;
}

#[derive(Clone)]
struct SendContext {
    platform: String,
    target: Option<RuntimeMessageTarget>,
}

fn send_context(event: &Event<'_>) -> SendContext {
    SendContext {
        platform: event.platform().to_string(),
        target: event.message_target().ok(),
    }
}

/// 命令回复：OneBot 等平台主动发送，不引用触发消息；QQ 官方保留被动回复。
async fn send_now(bot: &Bot, message: impl Into<SendableMessage>) -> Result<()> {
    let message = message.into();
    if let Ok(context) = SEND_CONTEXT.try_with(Clone::clone)
        && context.platform != "qq_official"
        && let Some(target) = context.target.as_ref()
    {
        bot.send_routed(target, message).await?;
        return Ok(());
    }
    Ok(bot.send(message).await?)
}

/// 命令回复图片：规则同 [`send_now`]。
async fn send_image_now(bot: &Bot, image: impl Into<ImageSource>) -> Result<()> {
    if let Ok(context) = SEND_CONTEXT.try_with(Clone::clone)
        && context.platform != "qq_official"
        && let Some(target) = context.target.as_ref()
    {
        bot.send_image_routed(target, image).await?;
        return Ok(());
    }
    Ok(bot.send_image(image).await?)
}

/// 给 QQ 官方回复补上被动回复上下文，其他平台保持直接发送。
///
/// QQ 官方的 `reply_current` 表示“回复当前用户消息”（被动回复配额），不是可见的
/// 引用气泡；OneBot 的 `reply_current` 会生成 reply 段，所以这里只对 QQ 官方开启。
fn with_passive_reply(event: &Event<'_>, mut response: PluginResponse) -> PluginResponse {
    if event.platform() == "qq_official"
        && let PluginResponse::Reply(action) = &mut response
    {
        action["reply_current"] = Value::Bool(true);
    }
    response
}

async fn handle_make(
    bot: &Bot,
    event: &Event<'_>,
    args: &str,
    state: &MemesState,
    context: &PluginContext,
    config: &Config,
    report_errors: bool,
) -> Result<PluginResponse> {
    let raw_args = args.trim();
    if raw_args.is_empty() {
        return Ok(PluginResponse::Continue);
    }
    // 先记下 @ 到的人，再从文字里剔除 `[...]` 占位和 @ID 文本形态。
    let mentions = mention_identities(event, raw_args);
    let at_ids = mention_ids(event, raw_args);
    let stripped = strip_message_placeholders(raw_args);
    let args = strip_mention_markup(&stripped, &at_ids);
    let args = args.trim();
    if args.is_empty() {
        return Ok(PluginResponse::Continue);
    }

    let all_infos = match load_infos(state, context, config).await {
        Ok(infos) => infos,
        Err(error) => {
            tracing::warn!(error = %error, "读取表情列表失败");
            if report_errors {
                return Ok(with_passive_reply(
                    event,
                    event.reply_text(error.user_message(&config.api_url)),
                ));
            }
            return Ok(PluginResponse::Continue);
        }
    };
    let infos = visible_infos(state, all_infos.as_slice(), config);

    let resolved = match args::resolve(infos.as_slice(), args) {
        Ok(Some(resolved)) => resolved,
        Ok(None) => return Ok(PluginResponse::Continue),
        Err(message) => {
            return Ok(with_passive_reply(event, event.reply_text(message)));
        }
    };
    if let Some(word) = blocked_word(config, args) {
        return Ok(with_passive_reply(
            event,
            event.reply_text(format!("输入包含违禁词「{word}」，已拒绝绘制。")),
        ));
    }
    let info = resolved.info.clone();
    let mut texts = resolved.texts;
    let avatars = avatars_for_texts(event, &mut texts, &mentions);
    let mut nicknames = Vec::new();
    fill_texts_from_mentions(bot, event, &info, &mut texts, &mentions, &mut nicknames).await;
    // 纯文字模板不需要图片；不要为了读取引用图而让一条纯文字表情失败。
    let sources = if info.params.max_images == 0 {
        Vec::new()
    } else {
        inputs::ordered_image_sources(
            event,
            config.allow_reply_images,
            config.allow_message_images,
        )
    };
    match prepare_meme(
        bot,
        event,
        state,
        context,
        config,
        &info,
        MemeInput {
            texts,
            sources,
            avatars,
            options: resolved.options,
        },
    )
    .await?
    {
        MemeOutcome::Image(bytes) => {
            record_usage(state);
            Ok(with_passive_reply(
                event,
                event.reply(MessageSegment::image(format!(
                    "base64://{}",
                    STANDARD.encode(bytes)
                ))),
            ))
        }
        MemeOutcome::Text(message) => Ok(with_passive_reply(event, event.reply_text(message))),
    }
}

async fn meme_usage(
    bot: &Bot,
    _event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    send_help_image(bot, state).await
}

async fn meme_help(
    bot: &Bot,
    _event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    send_help_image(bot, state).await
}

async fn send_help_image(bot: &Bot, state: &MemesState) -> Result<()> {
    let context = state.context.clone();
    let config = context.typed_config::<Config>()?;
    match render::render_help_png(&config.command_prefix) {
        Ok(png) => send_image_now(bot, png).await?,
        Err(error) => {
            tracing::warn!(error = %error, "渲染帮助图失败，回退文本");
            send_now(bot, HELP).await?;
        }
    }
    Ok(())
}

async fn list_templates(
    bot: &Bot,
    _event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    if infos.is_empty() {
        send_now(
            bot,
            "表情生成服务返回 0 个表情，请检查 meme-generator 的表情资源。",
        )
        .await?;
        return Ok(());
    }
    let settings = lock_read(&state.tags).clone();
    let items = infos
        .iter()
        .map(|info| {
            let blocked_tags = settings.blocked_tags(info);
            let enabled_override = settings.is_key_enabled(&info.key);
            let key_blocked = settings.is_key_disabled(&info.key) && !enabled_override;
            let mut reasons = Vec::new();
            if let Some(reason) = type_block_reason(&config, info) {
                reasons.push(reason.to_string());
            }
            if key_blocked {
                reasons.push("单独禁用".to_string());
            }
            if !blocked_tags.is_empty() && !enabled_override {
                reasons.push(format!("标签：{}", blocked_tags.join("、")));
            }
            render::MemeListItem {
                label: first_keyword(info),
                key: info.key.clone(),
                disabled: !reasons.is_empty(),
                reason: reasons.join("；"),
            }
        })
        .collect::<Vec<_>>();
    let backend = lock_read(&state.backend).map(Backend::label).unwrap_or("?");
    match render::render_meme_list_png(&items, backend) {
        Ok(png) => {
            send_image_now(bot, png).await?;
        }
        Err(error) => {
            tracing::warn!(error = %error, "渲染表情总览失败");
            send_now(
                bot,
                format!("表情总览渲染失败：{error:#}。共 {} 个表情。", infos.len()),
            )
            .await?;
        }
    }
    Ok(())
}

async fn template_detail(
    bot: &Bot,
    _event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let query = data.args.trim();
    if query.is_empty() {
        send_now(bot, "用法：表情详情 <关键词>").await?;
        return Ok(());
    }

    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let Some(info) = args::find_meme(infos.as_slice(), query) else {
        send_now(
            bot,
            format!("没找到表情「{query}」。发送「表情搜索 {query}」查找。"),
        )
        .await?;
        return Ok(());
    };
    if let Some(reason) = type_block_reason(&config, info) {
        send_now(bot, format!("表情 {} 当前已禁用：{reason}。", info.key)).await?;
        return Ok(());
    }
    let (key_blocked, enabled_override, blocked) = {
        let settings = lock_read(&state.tags);
        (
            settings.is_key_disabled(&info.key),
            settings.is_key_enabled(&info.key),
            settings.blocked_tags(info),
        )
    };
    if key_blocked && !enabled_override {
        send_now(
            bot,
            format!(
                "表情 {} 已被单独禁用。管理员可发送「启用表情 {}」恢复。",
                info.key, info.key
            ),
        )
        .await?;
        return Ok(());
    }
    if !blocked.is_empty() && !enabled_override {
        send_now(bot, format!(
            "表情 {} 已被标签「{}」禁用。管理员可发送「启用标签 {}」恢复，或「启用表情 {}」单独放行。",
            info.key,
            blocked.join("、"),
            blocked.join(" "),
            info.key
        ))
        .await?;
        return Ok(());
    }

    let keywords = info.keywords.join("、");
    let tags = if info.tags.is_empty() {
        "无".to_string()
    } else {
        info.tags.join("、")
    };
    let mut lines = vec![
        format!("{}（{}）", first_keyword(info), info.key),
        format!("关键词：{keywords}"),
        format!("标签：{tags}"),
        format!(
            "图片：{}",
            count_range(info.params.min_images, info.params.max_images, "张")
        ),
        format!(
            "文字：{}",
            count_range(info.params.min_texts, info.params.max_texts, "段")
        ),
    ];
    if !info.params.default_texts.is_empty() {
        lines.push(format!(
            "默认文字：{}",
            info.params.default_texts.join("、")
        ));
    }
    if !info.params.options.is_empty() {
        lines.push("选项（前缀可省略）：".to_string());
        lines.extend(info.params.options.iter().map(describe_option));
    }
    if !info.shortcuts.is_empty() {
        let shortcuts = info
            .shortcuts
            .iter()
            .map(|shortcut| {
                shortcut
                    .humanized
                    .clone()
                    .unwrap_or_else(|| shortcut.pattern.clone())
            })
            .collect::<Vec<_>>()
            .join("、");
        lines.push(format!("快捷：{shortcuts}"));
    }
    if enabled_override && !blocked.is_empty() {
        lines.push(format!(
            "已通过「启用表情」覆盖标签禁用：{}",
            blocked.join("、")
        ));
    }
    let mut detail_body = lines.join("\n");
    let usage = format!("用法：表情 {} [选项] 文字1 文字2", first_keyword(info));
    let mut preview = None;
    let mut preview_error = None;
    match resolve_backend(state, &context, &config).await {
        Ok(backend) => match build_api(&context, &config, backend) {
            Ok(api) => {
                let image_count = if info.params.max_images == 0 {
                    0
                } else {
                    info.params.min_images.max(1).min(info.params.max_images)
                };
                let mut preview_texts = info.params.default_texts.clone();
                while preview_texts.len() < info.params.min_texts {
                    preview_texts.push("示例文字".to_string());
                }
                preview_texts.truncate(info.params.max_texts);
                let blank = match context.assets().read("naiwa.png").await {
                    Ok(bytes) if image::load_from_memory(&bytes).is_ok() => bytes.to_vec(),
                    Ok(_) => {
                        tracing::warn!("naiwa.png 不是有效图片，使用内置素材");
                        fallback_preview_image()
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "读取 naiwa.png 失败，使用内置素材");
                        fallback_preview_image()
                    }
                };
                if blank.is_empty() {
                    preview_error = Some("读取详情示意图素材失败".to_string());
                }
                if !blank.is_empty() {
                    let images = (0..image_count)
                        .map(|_| ImageInput {
                            name: "image".to_string(),
                            data: blank.clone(),
                        })
                        .collect::<Vec<_>>();
                    match api
                        .generate(&info.key, &preview_texts, &images, &json!({}), &[])
                        .await
                    {
                        Ok(png) => preview = Some(png),
                        Err(error) => preview_error = Some(error.user_message(&config.api_url)),
                    }
                }
            }
            Err(error) => preview_error = Some(error.user_message(&config.api_url)),
        },
        Err(error) => preview_error = Some(error.user_message(&config.api_url)),
    }
    if let Some(error) = preview_error {
        tracing::warn!(error = %error, key = %info.key, "生成表情详情示意图失败");
        detail_body.push_str(&format!("\n\n示意图生成失败：{error}"));
    }
    match preview {
        Some(png) => {
            let message = vec![
                MessageSegment::text(format!("{detail_body}\n\n")),
                MessageSegment::image(format!("base64://{}", STANDARD.encode(png))),
                MessageSegment::text(format!("\n{usage}")),
            ];
            send_now(bot, message).await?;
        }
        None => {
            send_now(bot, format!("{detail_body}\n\n{usage}")).await?;
        }
    }
    Ok(())
}

fn describe_option(option: &api::MemeOption) -> String {
    let flags = option.parser_flags();
    let short = flags.short_aliases.first().cloned().or_else(|| {
        flags
            .short
            .then(|| option.name().chars().next().map(|ch| ch.to_string()))
            .flatten()
    });
    let flag = if flags.long {
        format!("--{}", option.name())
    } else if let Some(short) = short {
        format!("-{short}")
    } else {
        format!("--{}", option.name())
    };
    let kind = if option.is_boolean() { "" } else { " <值>" };
    let default = option
        .display_default()
        .map(|value| format!("，默认 {value}"))
        .unwrap_or_default();
    let description = option
        .description()
        .map(|description| format!("：{description}"))
        .unwrap_or_default();
    format!("{flag}{kind}{default}{description}")
}

async fn disable_tags(
    bot: &Bot,
    _event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let tags = parse_tags(&data.args);
    if tags.is_empty() {
        send_now(
            bot,
            "用法：禁用标签 <标签1,标签2>，发送「标签列表」查看可用标签。",
        )
        .await?;
        return Ok(());
    }
    let infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let known = infos
        .iter()
        .flat_map(|info| info.tags.iter().cloned())
        .map(|tag| tag.to_lowercase())
        .collect::<std::collections::HashSet<_>>();
    let unknown = tags
        .iter()
        .filter(|tag| !known.contains(*tag))
        .cloned()
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        send_now(
            bot,
            format!(
                "未找到标签：{}。发送「标签列表」查看可用标签。",
                unknown.join("、")
            ),
        )
        .await?;
        return Ok(());
    }
    let affected_keys = infos
        .iter()
        .filter(|info| {
            info.tags
                .iter()
                .any(|tag| tags.contains(&tag.trim().to_lowercase()))
        })
        .map(|info| info.key.clone())
        .collect::<std::collections::HashSet<_>>();
    let mut changed = Vec::new();
    let revoked = {
        let mut settings = lock_write(&state.tags);
        for tag in &tags {
            if !settings.disabled.contains(tag) {
                settings.disabled.push(tag.clone());
                changed.push(tag.clone());
            }
        }
        settings.disabled.sort();
        settings.disabled.dedup();

        // 即使标签之前已经禁用，也要取消这些标签下“单独启用”的表情，
        // 这样再次发送「禁用标签」能重新压过「启用表情」。
        let before = settings.enabled_keys.len();
        settings
            .enabled_keys
            .retain(|key| !affected_keys.contains(key));
        before - settings.enabled_keys.len()
    };
    if changed.is_empty() && revoked == 0 {
        send_now(bot, format!("标签 {} 已经处于禁用状态。", tags.join("、"))).await?;
        return Ok(());
    }
    save_tag_settings(state, &context).await?;
    let affected = infos
        .iter()
        .filter(|info| {
            info.tags
                .iter()
                .any(|tag| tags.contains(&tag.trim().to_lowercase()))
        })
        .count();
    let mut message = if changed.is_empty() {
        format!("标签 {} 已处于禁用状态", tags.join("、"))
    } else {
        format!("已禁用标签：{}", changed.join("、"))
    };
    if revoked > 0 {
        message.push_str(&format!("，并取消了 {revoked} 个单独启用覆盖"));
    }
    message.push_str(&format!(
        "，影响 {affected} 个表情。发送「标签列表」查看状态。"
    ));
    send_now(bot, message).await?;
    Ok(())
}

async fn enable_tags(
    bot: &Bot,
    _event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, _config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let tags = parse_tags(&data.args);
    if tags.is_empty() {
        send_now(
            bot,
            "用法：启用标签 <标签1,标签2>，发送「标签列表」查看可用标签。",
        )
        .await?;
        return Ok(());
    }
    let mut changed = Vec::new();
    {
        let mut settings = lock_write(&state.tags);
        for tag in &tags {
            if let Some(index) = settings.disabled.iter().position(|item| item == tag) {
                settings.disabled.remove(index);
                changed.push(tag.clone());
            }
        }
    }
    if changed.is_empty() {
        send_now(bot, format!("标签 {} 没有被禁用。", tags.join("、"))).await?;
        return Ok(());
    }
    save_tag_settings(state, &context).await?;
    send_now(bot, format!("已启用标签：{}。", changed.join("、"))).await?;
    Ok(())
}

async fn disable_meme(
    bot: &Bot,
    _event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let raw = data.args.trim();
    if raw.is_empty() {
        send_now(
            bot,
            "用法：禁用表情 <名称1,名称2>；多个名称用逗号或空格分隔。",
        )
        .await?;
        return Ok(());
    }
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let (targets, unknown) = find_memes(infos.as_slice(), raw);
    if !unknown.is_empty() {
        send_now(
            bot,
            format!(
                "未找到表情：{}。发送「表情列表」查看名称。",
                unknown.join("、")
            ),
        )
        .await?;
        return Ok(());
    }
    if targets.is_empty() {
        send_now(bot, "没有可禁用的表情名称。").await?;
        return Ok(());
    }

    let mut changed = Vec::new();
    let mut revoked = Vec::new();
    let mut already = Vec::new();
    {
        let mut settings = lock_write(&state.tags);
        for info in &targets {
            let key = &info.key;
            if let Some(index) = settings.enabled_keys.iter().position(|item| item == key) {
                settings.enabled_keys.remove(index);
                revoked.push(key.clone());
            }
            if settings.disabled_keys.contains(key) {
                if !revoked.iter().any(|item| item == key) {
                    already.push(key.clone());
                }
            } else {
                settings.disabled_keys.push(key.clone());
                changed.push(key.clone());
            }
        }
        settings.disabled_keys.sort();
        settings.disabled_keys.dedup();
    }
    if changed.is_empty() && revoked.is_empty() {
        send_now(bot, format!("表情 {} 已经是禁用状态。", already.join("、"))).await?;
        return Ok(());
    }
    save_tag_settings(state, &context).await?;
    let labels = targets
        .iter()
        .filter(|info| changed.contains(&info.key) || revoked.contains(&info.key))
        .map(|info| format!("{}（{}）", first_keyword(info), info.key))
        .collect::<Vec<_>>();
    let mut message = format!("已禁用表情：{}", labels.join("、"));
    if !revoked.is_empty() {
        message.push_str(&format!("，同时取消了 {} 个单独启用覆盖", revoked.len()));
    }
    message.push('。');
    send_now(bot, message).await?;
    Ok(())
}

async fn enable_meme(
    bot: &Bot,
    _event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let raw = data.args.trim();
    if raw.is_empty() {
        send_now(
            bot,
            "用法：启用表情 <名称1,名称2>；多个名称用逗号或空格分隔。",
        )
        .await?;
        return Ok(());
    }
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let (targets, unknown) = find_memes(infos.as_slice(), raw);
    if !unknown.is_empty() {
        send_now(
            bot,
            format!(
                "未找到表情：{}。发送「表情列表」查看名称。",
                unknown.join("、")
            ),
        )
        .await?;
        return Ok(());
    }
    if targets.is_empty() {
        send_now(bot, "没有可启用的表情名称。").await?;
        return Ok(());
    }

    let mut changed = Vec::new();
    let mut overridden = Vec::new();
    {
        let mut settings = lock_write(&state.tags);
        for info in &targets {
            let key = &info.key;
            let tag_blocked = info.tags.iter().any(|tag| settings.is_disabled(tag));
            let key_disabled = settings.is_key_disabled(key);
            if !tag_blocked && !key_disabled {
                continue;
            }
            if let Some(index) = settings.disabled_keys.iter().position(|item| item == key) {
                settings.disabled_keys.remove(index);
            }
            if tag_blocked {
                if !settings.is_key_enabled(key) {
                    settings.enabled_keys.push(key.clone());
                }
                overridden.push(key.clone());
            } else if let Some(index) = settings.enabled_keys.iter().position(|item| item == key) {
                settings.enabled_keys.remove(index);
            }
            changed.push(key.clone());
        }
        settings.enabled_keys.sort();
        settings.enabled_keys.dedup();
    }
    if changed.is_empty() {
        send_now(
            bot,
            format!(
                "表情 {} 没有被禁用。",
                targets
                    .iter()
                    .map(|info| format!("{}（{}）", first_keyword(info), info.key))
                    .collect::<Vec<_>>()
                    .join("、")
            ),
        )
        .await?;
        return Ok(());
    }
    save_tag_settings(state, &context).await?;
    let labels = targets
        .iter()
        .filter(|info| changed.contains(&info.key))
        .map(|info| format!("{}（{}）", first_keyword(info), info.key))
        .collect::<Vec<_>>();
    let mut message = format!("已启用表情：{}", labels.join("、"));
    if !overridden.is_empty() {
        message.push_str(&format!(
            "，其中 {} 个将覆盖标签禁用；再次禁用对应标签会重新禁用它们",
            overridden.len()
        ));
    }
    message.push('。');
    send_now(bot, message).await?;
    Ok(())
}

async fn list_tags(
    bot: &Bot,
    _event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let settings = lock_read(&state.tags).clone();
    let available_keys = visible_infos(state, infos.as_slice(), &config)
        .into_iter()
        .map(|info| info.key)
        .collect::<std::collections::HashSet<_>>();
    let mut totals = std::collections::BTreeMap::<String, usize>::new();
    let mut available = std::collections::BTreeMap::<String, usize>::new();
    for info in infos.iter() {
        for tag in &info.tags {
            *totals.entry(tag.clone()).or_default() += 1;
            if available_keys.contains(&info.key) {
                *available.entry(tag.clone()).or_default() += 1;
            }
        }
    }
    if totals.is_empty() {
        send_now(bot, "当前后端表情没有标签。").await?;
        return Ok(());
    }
    let items = totals
        .iter()
        .map(|(tag, total)| {
            let disabled = settings.is_disabled(tag);
            render::TagListItem {
                label: tag.clone(),
                count: if disabled {
                    *total
                } else {
                    available.get(tag).copied().unwrap_or(0)
                },
                disabled,
            }
        })
        .collect::<Vec<_>>();
    match render::render_tag_list_png(&items) {
        Ok(png) => send_image_now(bot, png).await?,
        Err(error) => {
            tracing::warn!(error = %error, "渲染标签总览失败");
            let mut lines = items
                .iter()
                .map(|item| {
                    format!(
                        "{}（{}）[{}]",
                        item.label,
                        item.count,
                        if item.disabled { "禁用" } else { "可用" }
                    )
                })
                .collect::<Vec<_>>();
            lines.sort();
            send_now(bot, format!(
                "标签总览：\n{}\n\n禁用标签 / 启用标签 管理标签；禁用表情 / 启用表情 管理单个表情。",
                lines.join("\n")
            ))
            .await?;
        }
    }
    Ok(())
}

fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for part in raw.split([',', '，', '、', ';', '；', '|', ' ', '\t', '\n']) {
        let tag = part
            .trim()
            .trim_matches(|character| {
                matches!(
                    character,
                    '<' | '>' | '《' | '》' | '「' | '」' | '【' | '】'
                )
            })
            .trim()
            .to_lowercase();
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

fn trim_meme_brackets(value: &str) -> &str {
    value
        .trim()
        .trim_matches(|character| {
            matches!(
                character,
                '<' | '>' | '《' | '》' | '「' | '」' | '【' | '】'
            )
        })
        .trim()
}

/// 解析一个或多个表情名称。整个参数先按单个名称匹配，匹配不到再按逗号/空格拆分。
fn find_memes<'a>(infos: &'a [MemeInfo], raw: &str) -> (Vec<&'a MemeInfo>, Vec<String>) {
    let raw = raw.trim();
    let whole = trim_meme_brackets(raw);
    let queries = if !whole.is_empty() && args::find_meme(infos, whole).is_some() {
        vec![whole.to_string()]
    } else {
        raw.split([',', '，', '、', ';', '；', '|', ' ', '\t', '\n'])
            .map(trim_meme_brackets)
            .filter(|query| !query.is_empty())
            .fold(Vec::<String>::new(), |mut queries, query| {
                if !queries.iter().any(|item| item.eq_ignore_ascii_case(query)) {
                    queries.push(query.to_string());
                }
                queries
            })
    };

    let mut targets = Vec::new();
    let mut unknown = Vec::new();
    for query in queries {
        match args::find_meme(infos, &query) {
            Some(info) => {
                if !targets.iter().any(|item: &&MemeInfo| item.key == info.key) {
                    targets.push(info);
                }
            }
            None => {
                if !unknown
                    .iter()
                    .any(|item: &String| item.eq_ignore_ascii_case(&query))
                {
                    unknown.push(query);
                }
            }
        }
    }
    (targets, unknown)
}

async fn search_memes(
    bot: &Bot,
    _event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let query = data.args.trim();
    if query.is_empty() {
        send_now(bot, "用法：表情搜索 <关键词>").await?;
        return Ok(());
    }

    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let backend = match resolve_backend(state, &context, &config).await {
        Ok(backend) => backend,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let api = match build_api(&context, &config, backend) {
        Ok(api) => api,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let infos = visible_infos(state, infos.as_slice(), &config);
    let keys = if backend == Backend::Python {
        let query = query.to_lowercase();
        infos
            .iter()
            .filter(|info| {
                info.key.to_lowercase().contains(&query)
                    || info
                        .keywords
                        .iter()
                        .any(|keyword| keyword.to_lowercase().contains(&query))
                    || info
                        .tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&query))
            })
            .map(|info| info.key.clone())
            .collect::<Vec<_>>()
    } else {
        match api.search(query, true).await {
            Ok(keys) => keys,
            Err(error) => {
                reply_api_error(bot, &config, &error).await?;
                return Ok(());
            }
        }
    };

    let mut found = Vec::new();
    for key in keys {
        if let Some(info) = infos.iter().find(|info| info.key == key) {
            found.push(info);
        }
        if found.len() >= 40 {
            break;
        }
    }
    if found.is_empty() {
        send_now(bot, format!("没有找到与「{query}」相关的表情。")).await?;
        return Ok(());
    }

    let mut text = format!(
        "找到 {} 个相关表情：
",
        found.len()
    );
    for (index, info) in found.iter().enumerate() {
        text.push_str(&format!(
            "{}. {}（{}）
",
            index + 1,
            first_keyword(info),
            info.key
        ));
    }
    text.push_str(
        "
发送「表情 <关键词>」制作。",
    );
    send_now(bot, text).await?;
    Ok(())
}

async fn random_meme(
    bot: &Bot,
    event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let all_infos = match load_infos(state, &context, &config).await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let infos = visible_infos(state, all_infos.as_slice(), &config);

    let raw_args = data.args.trim();
    // 与直接制作一致：@ 到的人单独记下，文字里不保留 `[...]` 占位和 @ID。
    let mentions = mention_identities(event, raw_args);
    let at_ids = mention_ids(event, raw_args);
    let stripped = strip_message_placeholders(raw_args);
    let raw = strip_mention_markup(&stripped, &at_ids);
    let raw = raw.trim();
    if let Some(word) = blocked_word(&config, raw) {
        send_now(bot, format!("输入包含违禁词「{word}」，已拒绝绘制。")).await?;
        return Ok(());
    }
    let sources = inputs::ordered_image_sources(
        event,
        config.allow_reply_images,
        config.allow_message_images,
    );

    let mut candidates = Vec::new();
    let mut nicknames = Vec::new();
    let mut text_count_hint = None;
    for info in infos.iter() {
        let Ok(parsed) = args::parse_for_info(info, raw) else {
            continue;
        };
        text_count_hint.get_or_insert(parsed.texts.len());
        let mut texts = parsed.texts;
        let avatars = avatars_for_texts(event, &mut texts, &mentions);
        fill_texts_from_mentions(bot, event, info, &mut texts, &mentions, &mut nicknames).await;
        let text_count = if texts.is_empty() && !info.params.default_texts.is_empty() {
            info.params.default_texts.len()
        } else {
            texts.len()
        };
        let image_count = (sources.len() + avatars.len()).min(info.params.max_images);
        if text_count >= info.params.min_texts
            && text_count <= info.params.max_texts
            && image_count >= info.params.min_images
            && image_count <= info.params.max_images
        {
            candidates.push((info.clone(), texts, avatars, parsed.options));
        }
    }
    if candidates.is_empty() {
        send_now(
            bot,
            format!(
                "没有符合当前图片/文字数量的表情（图片 {} 张，文字 {} 段）。",
                sources.len(),
                text_count_hint.unwrap_or_else(|| split_texts(raw).len())
            ),
        )
        .await?;
        return Ok(());
    }

    let (info, texts, avatars, options) = candidates.remove(random_index(candidates.len()));
    match prepare_meme(
        bot,
        event,
        state,
        &context,
        &config,
        &info,
        MemeInput {
            texts,
            sources,
            avatars,
            options,
        },
    )
    .await?
    {
        MemeOutcome::Image(bytes) => {
            record_usage(state);
            send_image_now(bot, bytes).await?
        }
        MemeOutcome::Text(message) => send_now(bot, message).await?,
    }
    Ok(())
}

async fn refresh_memes(
    bot: &Bot,
    _event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(());
    };
    let backend = match resolve_backend(state, &context, &config).await {
        Ok(backend) => backend,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let api = match build_api(&context, &config, backend) {
        Ok(api) => api,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let infos = match api.infos().await {
        Ok(infos) => infos,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let version = match api.version().await {
        Ok(version) => Some(version),
        Err(error) => {
            tracing::warn!(error = %error, "meme generator version request failed");
            None
        }
    };
    let count = infos.len();
    *lock_write(&state.infos) = Some(Arc::new(infos));
    let text = match version {
        Some(version) => format!("表情已更新：{count} 个，服务版本 {version}"),
        None => format!("表情已更新：{count} 个"),
    };
    send_now(bot, text).await?;
    Ok(())
}

async fn image_help(
    bot: &Bot,
    _event: &Event<'_>,
    _data: MatchData,
    _state: &MemesState,
) -> Result<()> {
    send_now(
        bot,
        "简单图片操作（仅 Rust 后端；图片和指令放同一条消息）：\n\
1. 水平翻转/左翻/右翻\n\
2. 竖直翻转/上翻/下翻\n\
3. 旋转 [角度]\n\
4. 缩放 100x100、100x、50%\n\
5. 裁剪 100x100、2:1、0,0,100,100\n\
6. 灰度 / 灰度图 / 黑白\n\
7. 反相/反色\n\
8. 横向拼接 / 纵向拼接（至少两张）\n\
9. gif分解 / gif合成 [帧间隔] / gif倒放 / gif变速 0.5x",
    )
    .await?;
    Ok(())
}

async fn flip_horizontal(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张图片。").await?;
        return Ok(());
    };
    send_image_result(bot, &config, api.flip_horizontal(image).await).await
}

async fn flip_vertical(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张图片。").await?;
        return Ok(());
    };
    send_image_result(bot, &config, api.flip_vertical(image).await).await
}

async fn rotate_image(
    bot: &Bot,
    event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张图片。").await?;
        return Ok(());
    };
    let degrees = match data.args.trim() {
        "" => None,
        value => match value.parse::<f32>() {
            Ok(value) => Some(value),
            Err(_) => {
                send_now(bot, "角度必须是数字，例如：旋转 90").await?;
                return Ok(());
            }
        },
    };
    send_image_result(bot, &config, api.rotate(image, degrees).await).await
}

async fn resize_image(
    bot: &Bot,
    event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张图片。").await?;
        return Ok(());
    };
    let value = data.args.trim();
    let (width, height) = if let Some(percent) = value.strip_suffix('%') {
        let Ok(percent) = percent.parse::<f64>() else {
            send_now(bot, "缩放格式示例：100x100、100x、50%").await?;
            return Ok(());
        };
        let info = match api.inspect_image(image).await {
            Ok(info) => info,
            Err(error) => {
                reply_api_error(bot, &config, &error).await?;
                return Ok(());
            }
        };
        (
            Some((f64::from(info.width) * percent / 100.0).round() as i32),
            Some((f64::from(info.height) * percent / 100.0).round() as i32),
        )
    } else {
        let mut parts = value.split(['x', 'X', '*', ',']);
        let width_text = parts.next().unwrap_or("").trim();
        let height_text = parts.next().unwrap_or("").trim();
        if width_text.is_empty() && height_text.is_empty() {
            send_now(bot, "缩放格式示例：100x100、100x、50%").await?;
            return Ok(());
        }
        let width = width_text.parse::<i32>().ok();
        let height = height_text.parse::<i32>().ok();
        if width.is_none() && height.is_none() {
            send_now(bot, "缩放格式示例：100x100、100x、50%").await?;
            return Ok(());
        }
        (width, height)
    };
    send_image_result(bot, &config, api.resize(image, width, height).await).await
}

async fn crop_image(
    bot: &Bot,
    event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张图片。").await?;
        return Ok(());
    };
    let value = data.args.trim();
    if let Some((left, top, right, bottom)) = parse_crop_bounds(value) {
        return send_image_result(
            bot,
            &config,
            api.crop(image, Some(left), Some(top), Some(right), Some(bottom))
                .await,
        )
        .await;
    }

    let info = match api.inspect_image(image).await {
        Ok(info) => info,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let Some((width, height)) = parse_crop_size(value, info.width, info.height) else {
        send_now(bot, "裁剪格式示例：100x100、2:1、0,0,100,100").await?;
        return Ok(());
    };
    let left = (i32::try_from(info.width).unwrap_or(i32::MAX) - width) / 2;
    let top = (i32::try_from(info.height).unwrap_or(i32::MAX) - height) / 2;
    let right = left + width;
    let bottom = top + height;
    send_image_result(
        bot,
        &config,
        api.crop(image, Some(left), Some(top), Some(right), Some(bottom))
            .await,
    )
    .await
}

async fn grayscale_image(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张图片。").await?;
        return Ok(());
    };
    send_image_result(bot, &config, api.grayscale(image).await).await
}

async fn invert_image(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张图片。").await?;
        return Ok(());
    };
    send_image_result(bot, &config, api.invert(image).await).await
}

async fn merge_horizontal(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    merge_images(bot, event, state, true).await
}

async fn merge_vertical(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    merge_images(bot, event, state, false).await
}

async fn merge_images(
    bot: &Bot,
    event: &Event<'_>,
    state: &MemesState,
    horizontal: bool,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    if images.len() < 2 {
        send_now(bot, "拼接至少需要两张图片。").await?;
        return Ok(());
    }
    let result = if horizontal {
        api.merge_horizontal(&images).await
    } else {
        api.merge_vertical(&images).await
    };
    send_image_result(bot, &config, result).await
}

async fn gif_split(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张 GIF 图片。").await?;
        return Ok(());
    };
    send_images_result(bot, &config, api.gif_split(image).await, 10).await
}

async fn gif_merge(
    bot: &Bot,
    event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    if images.len() < 2 {
        send_now(bot, "gif合成至少需要两张图片。").await?;
        return Ok(());
    }
    let duration = match data.args.trim() {
        "" => None,
        value => match value.parse::<f32>() {
            Ok(value) => Some(value),
            Err(_) => {
                send_now(bot, "帧间隔必须是数字，例如：gif合成 0.1").await?;
                return Ok(());
            }
        },
    };
    send_image_result(bot, &config, api.gif_merge(&images, duration).await).await
}

async fn gif_reverse(
    bot: &Bot,
    event: &Event<'_>,
    _data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张 GIF 图片。").await?;
        return Ok(());
    };
    send_image_result(bot, &config, api.gif_reverse(image).await).await
}

async fn gif_change_duration(
    bot: &Bot,
    event: &Event<'_>,
    data: MatchData,
    state: &MemesState,
) -> Result<()> {
    let Some((context, config, api)) = operation_context(bot, state).await? else {
        return Ok(());
    };
    let Some(images) = operation_images(bot, event, &context).await? else {
        return Ok(());
    };
    let Some(image) = images.first() else {
        send_now(bot, "请附带一张 GIF 图片。").await?;
        return Ok(());
    };
    let info = match api.inspect_image(image).await {
        Ok(info) => info,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(());
        }
    };
    let Some(duration) = parse_gif_duration(data.args.trim(), info.average_duration) else {
        send_now(bot, "变速格式示例：0.5x、50%、20fps、0.05s").await?;
        return Ok(());
    };
    if duration < 0.02 {
        send_now(
            bot,
            format!("帧间隔必须大于 0.02 秒（不超过 50 FPS），当前 {duration:.3} 秒。"),
        )
        .await?;
        return Ok(());
    }
    send_image_result(bot, &config, api.gif_change_duration(image, duration).await).await
}

async fn operation_context(
    bot: &Bot,
    state: &MemesState,
) -> Result<Option<(PluginContext, Config, MemeApi)>> {
    let Some((context, config)) = ready(bot, state).await? else {
        return Ok(None);
    };
    let backend = match resolve_backend(state, &context, &config).await {
        Ok(backend) => backend,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(None);
        }
    };
    let api = match build_api(&context, &config, backend) {
        Ok(api) => api,
        Err(error) => {
            reply_api_error(bot, &config, &error).await?;
            return Ok(None);
        }
    };
    Ok(Some((context, config, api)))
}

async fn operation_images(
    bot: &Bot,
    event: &Event<'_>,
    context: &PluginContext,
) -> Result<Option<Vec<Vec<u8>>>> {
    let sources = inputs::ordered_image_sources(event, true, true);
    match inputs::read_images(bot, event, context, &sources).await {
        Ok(images) => Ok(Some(images.into_iter().map(|image| image.data).collect())),
        Err(message) => {
            send_now(bot, message).await?;
            Ok(None)
        }
    }
}

async fn send_image_result(
    bot: &Bot,
    config: &Config,
    result: std::result::Result<Vec<u8>, ApiError>,
) -> Result<()> {
    match result {
        Ok(bytes) => {
            send_image_now(bot, bytes).await?;
        }
        Err(error) => {
            reply_api_error(bot, config, &error).await?;
        }
    }
    Ok(())
}

async fn send_images_result(
    bot: &Bot,
    config: &Config,
    result: std::result::Result<Vec<Vec<u8>>, ApiError>,
    limit: usize,
) -> Result<()> {
    match result {
        Ok(images) => {
            let total = images.len();
            if total == 0 {
                send_now(bot, "服务没有返回图片。").await?;
                return Ok(());
            }
            for image in images.into_iter().take(limit) {
                send_image_now(bot, image).await?;
            }
            if total > limit {
                send_now(bot, format!("共 {total} 张，已发送前 {limit} 张。")).await?;
            }
        }
        Err(error) => {
            reply_api_error(bot, config, &error).await?;
        }
    }
    Ok(())
}

fn parse_crop_bounds(value: &str) -> Option<(i32, i32, i32, i32)> {
    let parts = value
        .split([',', ' ', '，'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.len() != 4 {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
        parts[3].parse().ok()?,
    ))
}

fn parse_crop_size(value: &str, image_width: u32, image_height: u32) -> Option<(i32, i32)> {
    if let Some((width, height)) = value.split_once(':') {
        let width_ratio: f64 = width.trim().parse().ok()?;
        let height_ratio: f64 = height.trim().parse().ok()?;
        if width_ratio <= 0.0 || height_ratio <= 0.0 {
            return None;
        }
        let size =
            (f64::from(image_width) / width_ratio).min(f64::from(image_height) / height_ratio);
        return Some((
            (width_ratio * size).round() as i32,
            (height_ratio * size).round() as i32,
        ));
    }
    let (width, height) = value.split_once(['x', 'X', '*'])?;
    Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
}

fn parse_gif_duration(value: &str, average: Option<f32>) -> Option<f32> {
    let average = average.unwrap_or(0.1);
    let lower = value.to_ascii_lowercase();
    if let Some(fps) = lower.strip_suffix("fps") {
        let fps: f32 = fps.trim().parse().ok()?;
        return (fps > 0.0).then_some(1.0 / fps);
    }
    if let Some(millis) = lower.strip_suffix("ms") {
        let millis: f32 = millis.trim().parse().ok()?;
        return (millis > 0.0).then_some(millis / 1000.0);
    }
    if let Some(seconds) = lower.strip_suffix('s') {
        let seconds: f32 = seconds.trim().parse().ok()?;
        return (seconds > 0.0).then_some(seconds);
    }
    if let Some(factor) = lower.strip_suffix('x') {
        let factor: f32 = factor.trim().parse().ok()?;
        return (factor > 0.0).then_some(average / factor);
    }
    if let Some(percent) = lower.strip_suffix('%') {
        let percent: f32 = percent.trim().parse().ok()?;
        return (percent > 0.0).then_some(average / (percent / 100.0));
    }
    None
}

struct MemeInput {
    texts: Vec<String>,
    sources: Vec<String>,
    avatars: Vec<IdentityRef>,
    options: Value,
}

enum MemeOutcome {
    Image(Vec<u8>),
    Text(String),
}

async fn prepare_meme(
    bot: &Bot,
    event: &Event<'_>,
    state: &MemesState,
    context: &PluginContext,
    config: &Config,
    info: &MemeInfo,
    input: MemeInput,
) -> Result<MemeOutcome> {
    let MemeInput {
        texts,
        sources,
        avatars,
        options,
    } = input;
    let texts = match fit_texts(info, texts) {
        Ok(texts) => texts,
        Err(message) => return Ok(MemeOutcome::Text(message)),
    };

    let max_images = info.params.max_images;
    // 先读取全部候选源，单张失败会跳过，最后再按模板上限截断；
    // 否则第一张引用图 404 时，后面的当前消息图片会在读取前就被裁掉。
    let mut images = match inputs::read_images(bot, event, context, &sources).await {
        Ok(images) => images,
        Err(message) => return Ok(MemeOutcome::Text(message)),
    };

    let self_identity = inputs::self_identity(event);
    let mut used_self_avatar = false;
    let mut user_infos = Vec::new();
    for identity in avatars {
        let is_self = self_identity
            .as_ref()
            .is_some_and(|current| current == &identity);
        if is_self {
            used_self_avatar = true;
        }
        let name = if is_self {
            event.sender_nick().trim().to_string()
        } else {
            identity.value().to_string()
        };
        match inputs::read_avatar(bot, event, context, &identity).await {
            Ok(Some(data)) => {
                images.push(ImageInput {
                    name: if name.is_empty() {
                        "avatar".to_string()
                    } else {
                        name.clone()
                    },
                    data,
                });
                user_infos.push(json!({"name": name, "gender": "unknown"}));
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(error = %error, "读取 @ 头像失败");
            }
        }
    }

    if images.len() < info.params.min_images
        && config.auto_avatar
        && let Some(identity) = self_identity.as_ref()
        && !used_self_avatar
    {
        match inputs::read_avatar(bot, event, context, identity).await {
            Ok(Some(data)) => {
                let avatar = ImageInput {
                    name: event.sender_nick().trim().to_string(),
                    data,
                };
                if info.params.min_images == 2 && images.len() == 1 {
                    images.insert(0, avatar);
                } else {
                    images.push(avatar);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(error = %error, "读取发送者头像失败");
            }
        }
    }

    images.truncate(max_images);
    if images.len() < info.params.min_images {
        return Ok(MemeOutcome::Text(format!(
            "这个表情需要 {} 张图片，当前 {} 张。请把图片和指令放在同一条消息里，或 @ 需要的人。",
            range_text(info.params.min_images, info.params.max_images),
            images.len()
        )));
    }

    let backend = match resolve_backend(state, context, config).await {
        Ok(backend) => backend,
        Err(error) => return Ok(MemeOutcome::Text(error.user_message(&config.api_url))),
    };
    let api = match build_api(context, config, backend) {
        Ok(api) => api,
        Err(error) => return Ok(MemeOutcome::Text(error.user_message(&config.api_url))),
    };
    match api
        .generate(&info.key, &texts, &images, &options, &user_infos)
        .await
    {
        Ok(bytes) => Ok(MemeOutcome::Image(bytes)),
        Err(error) => Ok(MemeOutcome::Text(error.user_message(&config.api_url))),
    }
}

fn context_and_config(state: &MemesState) -> Result<(PluginContext, Config)> {
    let context = state.context.clone();
    let config = context.typed_config::<Config>()?;
    Ok((context, config))
}

async fn ready(bot: &Bot, state: &MemesState) -> Result<Option<(PluginContext, Config)>> {
    let (context, config) = context_and_config(state)?;
    if generator::will_auto_install(&context, &config).await {
        send_now(
            bot,
            "本机 meme-generator 未运行，正在自动安装/启动，可能耗时数分钟。",
        )
        .await?;
    }
    if let Err(error) = generator::ensure(&state.generator, &context, &config).await {
        tracing::warn!(error = %error, "自动准备 meme-generator 失败");
        send_now(bot, format!("自动准备 meme-generator 失败：{error:#}")).await?;
        return Ok(None);
    }
    Ok(Some((context, config)))
}

async fn resolve_backend(
    state: &MemesState,
    context: &PluginContext,
    config: &Config,
) -> std::result::Result<Backend, ApiError> {
    if let Some(backend) = *lock_read(&state.backend) {
        return Ok(backend);
    }
    let http = build_http(context.http(), config.timeout())?;
    let backend = MemeApi::detect(&config.api_url, http, config.backend_type()).await?;
    *lock_write(&state.backend) = Some(backend);
    Ok(backend)
}

fn build_api(
    context: &PluginContext,
    config: &Config,
    backend: Backend,
) -> std::result::Result<MemeApi, ApiError> {
    let http = build_http(context.http(), config.timeout())?;
    match backend {
        Backend::Rust => MemeApi::new(&config.api_url, http),
        Backend::Python => MemeApi::with_backend(&config.api_url, http, backend),
    }
}

fn blocked_word(config: &Config, text: &str) -> Option<String> {
    let text = text.to_lowercase();
    config
        .blocked_words
        .split([',', '，', '、', ';', '；', '|', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .find(|word| text.contains(&word.to_lowercase()))
        .map(ToOwned::to_owned)
}

fn tag_settings_path(context: &PluginContext) -> std::path::PathBuf {
    context.data_dir().join("disabled_tags.json")
}

async fn load_tag_settings(state: &MemesState, context: &PluginContext) {
    let path = tag_settings_path(context);
    let Ok(text) = tokio::fs::read_to_string(&path).await else {
        return;
    };
    match nuono_plugin::serde_json::from_str::<TagSettings>(&text) {
        Ok(mut settings) => {
            for tag in &mut settings.disabled {
                *tag = tag.trim().to_lowercase();
            }
            settings.disabled.sort();
            settings.disabled.dedup();
            settings.disabled_keys.sort();
            settings.disabled_keys.dedup();
            settings.enabled_keys.sort();
            settings.enabled_keys.dedup();
            *lock_write(&state.tags) = settings;
        }
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "读取标签禁用配置失败")
        }
    }
}

async fn save_tag_settings(state: &MemesState, context: &PluginContext) -> Result<()> {
    let settings = lock_read(&state.tags).clone();
    let path = tag_settings_path(context);
    let text = nuono_plugin::serde_json::to_string_pretty(&settings)
        .map_err(|error| anyhow::anyhow!("序列化标签配置失败: {error}"))?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| anyhow::anyhow!("创建标签配置目录失败: {error}"))?;
    }
    tokio::fs::write(&path, text)
        .await
        .map_err(|error| anyhow::anyhow!("写入标签配置失败: {error}"))?;
    Ok(())
}

fn meme_kind(info: &MemeInfo) -> &'static str {
    if info.params.max_images == 0 {
        "纯文字表情"
    } else if info.params.max_texts == 0 {
        "纯图片表情"
    } else {
        "图文混合表情"
    }
}

fn type_block_reason(config: &Config, info: &MemeInfo) -> Option<&'static str> {
    let enabled = match meme_kind(info) {
        "纯文字表情" => config.enable_text_memes,
        "纯图片表情" => config.enable_image_memes,
        _ => config.enable_mixed_memes,
    };
    (!enabled).then_some(match meme_kind(info) {
        "纯文字表情" => "纯文字表情已在控制台关闭",
        "纯图片表情" => "纯图片表情已在控制台关闭",
        _ => "图文混合表情已在控制台关闭",
    })
}

fn visible_infos(state: &MemesState, infos: &[MemeInfo], config: &Config) -> Vec<MemeInfo> {
    let settings = lock_read(&state.tags);
    infos
        .iter()
        .filter(|info| type_block_reason(config, info).is_none() && !settings.is_blocked(info))
        .cloned()
        .collect()
}

fn record_usage(state: &MemesState) {
    lock_write(&state.usage).record();
}

/// 插件公开统计：只包含聚合数字，不含账号、群组或用户信息。
///
/// 表情数量来自已缓存的表情列表；没有缓存时省略该项，避免在状态卡回调的
/// 400ms 预算内同步请求后端。
fn status_metrics_impl(state: &MemesState) -> Vec<PluginStatusMetric> {
    let mut metrics = Vec::new();
    if let Ok(config) = state.context.typed_config::<Config>()
        && let Some(infos) = lock_read(&state.infos).clone()
    {
        let settings = lock_read(&state.tags);
        let count = infos
            .iter()
            .filter(|info| type_block_reason(&config, info).is_none() && !settings.is_blocked(info))
            .count();
        metrics.push(PluginStatusMetric::new("可用表情", count.to_string()));
    }
    let (today, yesterday) = lock_write(&state.usage).snapshot();
    metrics.push(PluginStatusMetric::new("今日使用", today.to_string()));
    metrics.push(PluginStatusMetric::new("昨日使用", yesterday.to_string()));
    metrics
}

async fn load_infos(
    state: &MemesState,
    context: &PluginContext,
    config: &Config,
) -> std::result::Result<Arc<Vec<MemeInfo>>, ApiError> {
    let cached = lock_read(&state.infos).clone();
    if let Some(infos) = cached {
        return Ok(infos);
    }
    let backend = resolve_backend(state, context, config).await?;
    let api = build_api(context, config, backend)?;
    let infos = Arc::new(api.infos().await?);
    *lock_write(&state.infos) = Some(infos.clone());
    Ok(infos)
}

async fn reply_api_error(bot: &Bot, config: &Config, error: &ApiError) -> Result<()> {
    tracing::warn!(error = %error, "meme generator request failed");
    send_now(bot, error.user_message(&config.api_url)).await?;
    Ok(())
}

fn first_keyword(info: &MemeInfo) -> String {
    info.keywords
        .first()
        .cloned()
        .unwrap_or_else(|| info.key.clone())
}

fn is_reserved_command(text: &str) -> bool {
    RESERVED_COMMANDS
        .iter()
        .any(|command| starts_command(text, command))
}

fn starts_command(text: &str, command: &str) -> bool {
    text.get(..command.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(command))
        && text.get(command.len()..).is_some_and(command_boundary)
}

fn command_boundary(rest: &str) -> bool {
    rest.chars().next().is_none_or(|character| {
        character.is_whitespace()
            || matches!(
                character,
                '，' | '。' | '、' | ',' | '.' | '!' | '?' | ':' | ';' | '<' | '《' | '「' | '【'
            )
    })
}

/// 剥离直接制作路径上的句首 `[...]` 占位和真实 @ 提及，例如
/// `[图片]对称`、`[回复]@1550187139 对称`。
///
/// 命令匹配由宿主负责；这里再处理一次，保证没有走宿主命令路由的直接关键词也能命中。
/// 只剥离消息段里真实存在的 at，手打的 `@ID` 纯文本不受影响。
fn strip_leading_placeholders<'a>(event: &Event<'_>, mut text: &'a str) -> &'a str {
    let mentioned = mentioned_ids(event);
    loop {
        let trimmed = text.trim_start();
        let next = strip_leading_placeholder(trimmed)
            .or_else(|| strip_leading_at_mention(trimmed, &mentioned))
            .or_else(|| strip_leading_angle_mention(trimmed, &mentioned));
        match next {
            Some(rest) => text = rest,
            None => return trimmed,
        }
    }
}

fn strip_leading_placeholder(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('[')?;
    let end = rest.find(']')?;
    Some(&rest[end + 1..])
}

/// 去掉文本里全部 `[...]` 消息段占位（`[图片]`、`[回复]`、`[at ID]`、
/// `[CQ:at,qq=ID]` 等）。
///
/// 占位来自宿主对非文字消息段的投影，不是用户输入的文字；传给 meme-generator
/// 会被当成文字画进表情。未闭合的 `[` 原样保留，避免误删手打内容。
fn strip_message_placeholders(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        let after = &rest[start + 1..];
        let Some(end) = after.find(']') else {
            break;
        };
        result.push_str(&rest[..start]);
        rest = &after[end + 1..];
    }
    result.push_str(rest);
    result
}

/// 去掉真实 @ 提及的文本形态（`@ID`、`<@ID>`、`<@!ID>`）。
///
/// 只处理消息段或 `[at ID]` 占位里确实存在的 at，手打的 `@ID` 不受影响。
fn strip_mention_markup(text: &str, mentioned: &[String]) -> String {
    let mut current = text.to_string();
    for id in mentioned {
        if id.is_empty() {
            continue;
        }
        for pattern in [format!("<@!{id}>"), format!("<@{id}>"), format!("@{id}")] {
            current = strip_mention_pattern(&current, &pattern);
        }
    }
    current
}

/// 删除一处提及文本；`@ID` 后面必须是边界，避免 `@111` 吃掉 `@1111` 的前缀。
fn strip_mention_pattern(text: &str, pattern: &str) -> String {
    let needs_boundary = pattern.starts_with('@');
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find(pattern) {
        let after = &rest[index + pattern.len()..];
        let boundary = !needs_boundary
            || after
                .chars()
                .next()
                .is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_');
        result.push_str(&rest[..index]);
        if boundary {
            rest = after;
        } else {
            result.push_str(pattern);
            rest = after;
        }
    }
    result.push_str(rest);
    result
}

/// 提取消息段里真实 @ 到的用户 ID，不依赖发送者身份。
fn mentioned_ids(event: &Event<'_>) -> Vec<String> {
    let mut ids = Vec::new();
    let mut push = |id: String| {
        if !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    };
    if let Some(domain) = event.domain_event()
        && let DomainEventKind::Message(message) = &domain.kind
    {
        for segment in &message.segments {
            if let nuono_plugin::domain::MessageSegment::At { user_id } = segment {
                push(user_id.clone());
            }
        }
    }
    if let Some(segments) = event.message().and_then(Value::as_array) {
        for segment in segments {
            let kind = segment.get("type").and_then(Value::as_str);
            if !matches!(kind, Some("at") | Some("mention")) {
                continue;
            }
            let data = segment.get("data");
            if let Some(id) = data
                .and_then(|data| data.get("qq").or_else(|| data.get("user_id")))
                .and_then(|value| match value {
                    Value::String(value) => Some(value.clone()),
                    Value::Number(value) => Some(value.to_string()),
                    _ => None,
                })
            {
                push(id);
            }
        }
    }
    ids
}

fn strip_leading_at_mention<'a>(text: &'a str, mentioned: &[String]) -> Option<&'a str> {
    let rest = text.strip_prefix('@')?;
    mentioned
        .iter()
        .find_map(|id| rest.strip_prefix(id.as_str()))
}

fn strip_leading_angle_mention<'a>(text: &'a str, mentioned: &[String]) -> Option<&'a str> {
    let rest = text.strip_prefix("<@")?;
    let end = rest.find('>')?;
    let raw_target = &rest[..end];
    let target = raw_target.strip_prefix('!').unwrap_or(raw_target);
    mentioned
        .iter()
        .any(|id| id == target)
        .then(|| &rest[end + 1..])
}

fn strip_command_prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Some(text);
    }
    let head = text.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    Some(text[prefix.len()..].trim_start())
}

/// 正文里全部真实 @ 目标：消息段优先，再补文本占位里的 at。
fn mention_ids(event: &Event<'_>, raw_text: &str) -> Vec<String> {
    let mut ids = mentioned_ids(event);
    for id in inputs::at_ids_in_text(raw_text) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// 当前消息 @ 到的人：消息段里的 at 优先，再补 `[at ID]` 这类文本占位。
fn mention_identities(event: &Event<'_>, raw_text: &str) -> Vec<IdentityRef> {
    let mut identities = inputs::mentioned_identities(event);
    for identity in inputs::mentioned_identities_in_text(event, raw_text) {
        if !identities.contains(&identity) {
            identities.push(identity);
        }
    }
    identities
}

/// 表情必填文字不足时的兜底：先取被 @ 用户的昵称，再退回命令发起人的昵称。
///
/// 文本里的消息段占位（如 `[at 1111]`）已经被剔除，所以「鸡[at 1111]」只剩
/// 「鸡」；当表情完全没给文字时，用昵称补齐，避免把数字 ID 画进表情。
/// 有默认文案且完全没有文字时仍走模板默认值，保持原有行为。
///
/// 只补「一段都没给」的情况：用户已经写了部分文字时，缺几段交给 `fit_texts`
/// 明确提示。否则像 batitle 这种两段并排的模板，昵称会被当成第二段直接粘在
/// 用户文字后面（例如「测试」+ 发起人昵称），看起来像是把昵称画进了表情。
async fn fill_texts_from_mentions(
    bot: &Bot,
    event: &Event<'_>,
    info: &MemeInfo,
    texts: &mut Vec<String>,
    mentions: &[IdentityRef],
    nickname_cache: &mut Vec<(String, Option<String>)>,
) {
    if texts.len() >= info.params.min_texts {
        return;
    }
    if !texts.is_empty() {
        return;
    }
    if info.params.default_texts.len() >= info.params.min_texts {
        return;
    }
    let mut names: Vec<String> = Vec::new();
    if event.text().contains("自己") {
        push_unique_name(&mut names, event.sender_nick());
    }
    let display_names = inputs::mention_display_names(event);
    for identity in mentions {
        if texts.len() + names.len() >= info.params.min_texts {
            break;
        }
        let id = identity.value().as_str().to_string();
        let name = match display_names.iter().find(|(mentioned, _)| mentioned == &id) {
            Some((_, name)) => Some(name.clone()),
            None => match nickname_cache.iter().find(|(cached, _)| cached == &id) {
                Some((_, name)) => name.clone(),
                None => {
                    let name = inputs::read_nickname(bot, event, identity).await;
                    nickname_cache.push((id.clone(), name.clone()));
                    name
                }
            },
        };
        if let Some(name) = name {
            push_unique_name(&mut names, &name);
        }
    }
    if texts.len() + names.len() < info.params.min_texts {
        push_unique_name(&mut names, event.sender_nick());
    }
    for name in names {
        if texts.len() >= info.params.min_texts {
            break;
        }
        if !texts.iter().any(|text| text == &name) {
            texts.push(name);
        }
    }
}

fn push_unique_name(names: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if !name.is_empty() && !names.iter().any(|item| item == name) {
        names.push(name.to_string());
    }
}

fn avatars_for_texts(
    event: &Event<'_>,
    texts: &mut Vec<String>,
    mentions: &[IdentityRef],
) -> Vec<IdentityRef> {
    let mut avatars = Vec::new();
    if let Some(actor) = inputs::self_identity(event)
        && texts.iter().any(|text| text == "自己")
    {
        texts.retain(|text| text != "自己");
        avatars.push(actor);
    }
    for identity in mentions {
        if !avatars.contains(identity) {
            avatars.push(identity.clone());
        }
    }
    avatars
}

fn split_texts(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(ToOwned::to_owned).collect()
}

fn fit_texts(info: &MemeInfo, texts: Vec<String>) -> std::result::Result<Vec<String>, String> {
    let mut texts = if texts.is_empty() && !info.params.default_texts.is_empty() {
        info.params.default_texts.clone()
    } else {
        texts
    };
    // 普通输入在解析阶段已经按模板段数切好；这里只兜底快捷键预设等超量情况。
    // 不接收文字的表情（max_texts = 0）继续忽略传入文字，保持图片表情的旧行为。
    texts.truncate(info.params.max_texts);
    if texts.len() < info.params.min_texts {
        return Err(format!(
            "这个表情需要 {} 段文字，当前 {} 段。多段文字用空格分隔。",
            range_text(info.params.min_texts, info.params.max_texts),
            texts.len()
        ));
    }
    Ok(texts)
}

fn count_range(min: usize, max: usize, unit: &str) -> String {
    if min == 0 && max == 0 {
        "不需要".to_string()
    } else if min == max {
        format!("{min} {unit}")
    } else {
        format!("{min}~{max} {unit}")
    }
}

fn range_text(min: usize, max: usize) -> String {
    if min == max {
        min.to_string()
    } else {
        format!("{min}~{max}")
    }
}

fn random_index(length: usize) -> usize {
    if length <= 1 {
        return 0;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    (nanos % length as u128) as usize
}

fn lock_read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ── 两段式插件契约（SDK 破坏性更新后的入口）──────────────────────────────

macro_rules! meme_command {
    ($($wrapper:ident => $inner:ident),+ $(,)?) => {
        $(async fn $wrapper(
            bot: Bot,
            data: MatchData,
            snapshot: EventSnapshot,
            CmdState(state): CmdState<Arc<MemesState>>,
        ) -> CommandResult {
            let event = snapshot.as_event();
            SEND_CONTEXT
                .scope(send_context(&event), async {
                    $inner(&bot, &event, data, &state).await?;
                    Ok(())
                })
                .await
        })+
    };
}

meme_command! {
    cmd_meme_usage => meme_usage,
    cmd_meme_help => meme_help,
    cmd_list_templates => list_templates,
    cmd_template_detail => template_detail,
    cmd_disable_tags => disable_tags,
    cmd_enable_tags => enable_tags,
    cmd_disable_meme => disable_meme,
    cmd_enable_meme => enable_meme,
    cmd_list_tags => list_tags,
    cmd_search_memes => search_memes,
    cmd_random_meme => random_meme,
    cmd_refresh_memes => refresh_memes,
    cmd_image_help => image_help,
    cmd_flip_horizontal => flip_horizontal,
    cmd_flip_vertical => flip_vertical,
    cmd_rotate_image => rotate_image,
    cmd_resize_image => resize_image,
    cmd_crop_image => crop_image,
    cmd_grayscale_image => grayscale_image,
    cmd_invert_image => invert_image,
    cmd_merge_horizontal => merge_horizontal,
    cmd_merge_vertical => merge_vertical,
    cmd_gif_split => gif_split,
    cmd_gif_merge => gif_merge,
    cmd_gif_reverse => gif_reverse,
    cmd_gif_change_duration => gif_change_duration
}

fn build_commands(state: Arc<MemesState>) -> CommandGroup<Arc<MemesState>> {
    CommandGroup::with_state(state)
        .command_with("表情用法", cmd_meme_usage, |c| {
            c.aliases(["meme用法", "制作帮助"])
                .description("绘制表情包插件帮助图")
                .usage("表情用法")
        })
        .command_with("表情帮助", cmd_meme_help, |c| {
            c.aliases(["插件帮助", "meme帮助"])
                .description("绘制表情包插件帮助图")
                .usage("表情帮助")
        })
        .command_with("表情列表", cmd_list_templates, |c| {
            c.aliases(["表情包列表", "meme列表", "表情包制作"])
                .description("绘制全部表情总览图")
                .usage("表情列表")
        })
        .command_with("表情详情", cmd_template_detail, |c| {
            c.aliases(["meme详情", "表情说明", "表情示例", "查看表情"])
                .description("查看某个表情的参数和默认文字")
                .usage("表情详情 <关键词>")
        })
        .command_with("禁用标签", cmd_disable_tags, |c| {
            c.aliases(["关闭标签"])
                .permission(PermissionLevel::BotAdmin)
                .description("按标签禁用一批表情")
                .usage("禁用标签 <标签1,标签2>")
        })
        .command_with("启用标签", cmd_enable_tags, |c| {
            c.aliases(["开启标签"])
                .permission(PermissionLevel::BotAdmin)
                .description("恢复被标签禁用的表情")
                .usage("启用标签 <标签1,标签2>")
        })
        .command_with("禁用表情", cmd_disable_meme, |c| {
            c.aliases(["禁用单个表情"])
                .permission(PermissionLevel::BotAdmin)
                .description("禁用一个或多个表情")
                .usage("禁用表情 <名称1,名称2>")
        })
        .command_with("启用表情", cmd_enable_meme, |c| {
            c.aliases(["启用单个表情"])
                .permission(PermissionLevel::BotAdmin)
                .description("恢复被单独禁用或被标签禁用的表情")
                .usage("启用表情 <名称1,名称2>")
        })
        .command_with("标签列表", cmd_list_tags, |c| {
            c.aliases(["标签禁用列表"])
                .description("查看表情标签及禁用状态")
                .usage("标签列表")
        })
        .command_with("表情搜索", cmd_search_memes, |c| {
            c.aliases(["meme搜索", "搜索表情", "表情查找", "表情查询"])
                .description("在 meme-generator 中搜索表情")
                .usage("表情搜索 <关键词>")
        })
        .command_with("随机表情", cmd_random_meme, |c| {
            c.aliases(["随机meme", "随机表情包"])
                .description("按当前图片和文字数量随机挑选表情")
                .usage("随机表情 [文字1 文字2]")
        })
        .command_with("表情更新", cmd_refresh_memes, |c| {
            c.aliases(["刷新表情", "meme更新", "重载表情"])
                .description("刷新 meme-generator 的表情列表")
                .usage("表情更新")
        })
        .command_with("图片操作", cmd_image_help, |c| {
            c.aliases(["图片工具"])
                .description("查看简单图片操作与 GIF 编辑命令")
                .usage("图片操作")
        })
        .command_with("水平翻转", cmd_flip_horizontal, |c| {
            c.aliases(["左翻", "右翻"])
                .description("水平翻转图片")
                .usage("水平翻转")
        })
        .command_with("竖直翻转", cmd_flip_vertical, |c| {
            c.aliases(["上翻", "下翻"])
                .description("竖直翻转图片")
                .usage("竖直翻转")
        })
        .command_with("旋转", cmd_rotate_image, |c| {
            c.description("旋转图片，默认 90 度").usage("旋转 [角度]")
        })
        .command_with("缩放", cmd_resize_image, |c| {
            c.description("按尺寸或百分比缩放图片")
                .usage("缩放 100x100 / 100x / 50%")
        })
        .command_with("裁剪", cmd_crop_image, |c| {
            c.description("按尺寸、比例或边界裁剪图片")
                .usage("裁剪 100x100 / 2:1 / 0,0,100,100")
        })
        .command_with("灰度图", cmd_grayscale_image, |c| {
            c.aliases(["黑白", "灰度", "灰度化"])
                .description("把图片转成灰度图")
                .usage("灰度图")
        })
        .command_with("反相", cmd_invert_image, |c| {
            c.aliases(["反色"])
                .description("反相图片颜色")
                .usage("反相")
        })
        .command_with("横向拼接", cmd_merge_horizontal, |c| {
            c.description("把多张图片横向拼接")
                .usage("横向拼接（至少两张图）")
        })
        .command_with("纵向拼接", cmd_merge_vertical, |c| {
            c.description("把多张图片纵向拼接")
                .usage("纵向拼接（至少两张图）")
        })
        .command_with("gif分解", cmd_gif_split, |c| {
            c.description("把 GIF 拆成多张图片").usage("gif分解")
        })
        .command_with("gif合成", cmd_gif_merge, |c| {
            c.description("把多张图片合成 GIF")
                .usage("gif合成 [帧间隔秒]")
        })
        .command_with("gif倒放", cmd_gif_reverse, |c| {
            c.aliases(["倒放"]).description("倒放 GIF").usage("gif倒放")
        })
        .command_with("gif变速", cmd_gif_change_duration, |c| {
            c.description("调整 GIF 播放速度")
                .usage("gif变速 0.5x / 50% / 20fps / 0.05s")
        })
}

/// 运行期生命周期：把旧版 `on_enable/on_event/on_config_changed/on_disable` 挂到已挂载插件上。
struct MemesLifecycle {
    state: Arc<MemesState>,
}

impl std::fmt::Debug for MemesLifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemesLifecycle").finish_non_exhaustive()
    }
}

#[async_trait]
impl MountedLifecycle for MemesLifecycle {
    async fn on_enable(&mut self) -> NuonoResult<()> {
        enable_impl(&self.state).await?;
        Ok(())
    }

    async fn on_event(&self, event: &Event) -> NuonoResult<PluginResponse> {
        Ok(event_impl(&self.state, event).await?)
    }

    async fn on_config_changed(&mut self, _config: &Value) -> NuonoResult<()> {
        *lock_write(&self.state.infos) = None;
        *lock_write(&self.state.backend) = None;
        Ok(())
    }

    async fn status_metrics(
        &self,
        _request: &PluginStatusRequest,
    ) -> NuonoResult<Vec<PluginStatusMetric>> {
        Ok(status_metrics_impl(&self.state))
    }

    async fn on_disable(&mut self) -> NuonoResult<()> {
        generator::stop(&self.state.generator).await;
        Ok(())
    }

    async fn on_unload(&mut self) -> NuonoResult<()> {
        generator::stop(&self.state.generator).await;
        Ok(())
    }
}

async fn enable_impl(state: &Arc<MemesState>) -> Result<()> {
    let context = state.context.clone();
    let config = context.typed_config::<Config>()?;
    let state = state.clone();
    let worker = context.clone();
    context.spawn("memes-warmup", async move {
        if let Err(error) = generator::ensure(&state.generator, &worker, &config).await {
            tracing::warn!(error = %error, "准备 meme-generator 失败");
            return;
        }
        if let Err(error) = load_infos(&state, &worker, &config).await {
            tracing::warn!(error = %error, "预加载表情列表失败");
        }
    });
    Ok(())
}

fn split_command_text(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text
        .char_indices()
        .find(|(_, character)| character.is_whitespace())
    {
        Some((index, _)) => (&text[..index], text[index..].trim()),
        None => (text, ""),
    }
}

fn command_matches(command: &str, aliases: &[&str]) -> bool {
    aliases
        .iter()
        .any(|alias| command.eq_ignore_ascii_case(alias))
}

/// 旧宿主未剥离前缀时，插件接管非管理类注册命令。
///
/// 只在“原文与剥离后的文本不同”时调用，避免新宿主正常命令匹配后重复执行。
async fn handle_prefixed_command(
    bot: &Bot,
    event: &Event<'_>,
    text: &str,
    state: &MemesState,
) -> Result<Option<PluginResponse>> {
    let (command, args) = split_command_text(text);
    let data = || MatchData::new(command.to_string()).with_args(args.to_string());
    let handled: Result<bool> = SEND_CONTEXT
        .scope(send_context(event), async {
            if command_matches(command, &["表情用法", "meme用法", "制作帮助"]) {
                meme_usage(bot, event, data(), state).await?;
            } else if command_matches(command, &["表情帮助", "插件帮助", "meme帮助"]) {
                meme_help(bot, event, data(), state).await?;
            } else if command_matches(
                command,
                &["表情列表", "表情包列表", "meme列表", "表情包制作"],
            ) {
                list_templates(bot, event, data(), state).await?;
            } else if command_matches(
                command,
                &["表情详情", "meme详情", "表情说明", "表情示例", "查看表情"],
            ) {
                template_detail(bot, event, data(), state).await?;
            } else if command_matches(command, &["标签列表", "标签禁用列表"]) {
                list_tags(bot, event, data(), state).await?;
            } else if command_matches(
                command,
                &["表情搜索", "meme搜索", "搜索表情", "表情查找", "表情查询"],
            ) {
                search_memes(bot, event, data(), state).await?;
            } else if command_matches(command, &["随机表情", "随机meme", "随机表情包"]) {
                random_meme(bot, event, data(), state).await?;
            } else if command_matches(command, &["表情更新", "刷新表情", "meme更新", "重载表情"])
            {
                refresh_memes(bot, event, data(), state).await?;
            } else if command_matches(command, &["图片操作", "图片工具"]) {
                image_help(bot, event, data(), state).await?;
            } else if command_matches(command, &["水平翻转", "左翻", "右翻"]) {
                flip_horizontal(bot, event, data(), state).await?;
            } else if command_matches(command, &["竖直翻转", "上翻", "下翻"]) {
                flip_vertical(bot, event, data(), state).await?;
            } else if command_matches(command, &["旋转"]) {
                rotate_image(bot, event, data(), state).await?;
            } else if command_matches(command, &["缩放"]) {
                resize_image(bot, event, data(), state).await?;
            } else if command_matches(command, &["裁剪"]) {
                crop_image(bot, event, data(), state).await?;
            } else if command_matches(command, &["灰度", "灰度化", "灰度图", "黑白"]) {
                grayscale_image(bot, event, data(), state).await?;
            } else if command_matches(command, &["反相", "反色"]) {
                invert_image(bot, event, data(), state).await?;
            } else if command_matches(command, &["横向拼接"]) {
                merge_horizontal(bot, event, data(), state).await?;
            } else if command_matches(command, &["纵向拼接"]) {
                merge_vertical(bot, event, data(), state).await?;
            } else if command_matches(command, &["gif分解"]) {
                gif_split(bot, event, data(), state).await?;
            } else if command_matches(command, &["gif合成"]) {
                gif_merge(bot, event, data(), state).await?;
            } else if command_matches(command, &["gif倒放", "倒放"]) {
                gif_reverse(bot, event, data(), state).await?;
            } else if command_matches(command, &["gif变速"]) {
                gif_change_duration(bot, event, data(), state).await?;
            } else {
                return Ok(false);
            }
            Ok(true)
        })
        .await;
    Ok(handled?.then_some(PluginResponse::Stop))
}

async fn event_impl(state: &MemesState, event: &Event<'_>) -> Result<PluginResponse> {
    let context = state.context.clone();
    let config = context.typed_config::<Config>()?;
    let raw_text = event.command_text();
    let text = strip_leading_placeholders(event, raw_text);
    if text.is_empty() {
        return Ok(PluginResponse::Continue);
    }
    let Some(bot) = context.bot().cloned() else {
        return Ok(PluginResponse::Continue);
    };
    // 旧宿主不会先剥离 [..]/@ 前缀，导致注册命令匹配失败。
    // 插件在文本确实被前缀污染时接管非管理类命令，避免依赖宿主改动。
    if text != raw_text
        && let Some(response) = handle_prefixed_command(&bot, event, text, state).await?
    {
        return Ok(response);
    }
    if is_reserved_command(text) {
        return Ok(PluginResponse::Continue);
    }
    let Some(rest) = strip_command_prefix(text, &config.command_prefix) else {
        return Ok(PluginResponse::Continue);
    };
    let explicit_prefix = !config.command_prefix.trim().is_empty();
    if rest.is_empty() {
        if explicit_prefix {
            let prefix = &config.command_prefix;
            return match render::render_help_png(prefix) {
                Ok(png) => Ok(with_passive_reply(
                    event,
                    event.reply(MessageSegment::image(format!(
                        "base64://{}",
                        STANDARD.encode(png)
                    ))),
                )),
                Err(error) => {
                    tracing::warn!(error = %error, "渲染帮助图失败，回退文本");
                    Ok(with_passive_reply(event, event.reply_text(HELP)))
                }
            };
        }
        return Ok(PluginResponse::Continue);
    }
    if lock_read(&state.infos).is_none() {
        if !explicit_prefix {
            return Ok(PluginResponse::Continue);
        }
        if let Err(error) = generator::ensure(&state.generator, &context, &config).await {
            tracing::warn!(error = %error, "自动准备 meme-generator 失败");
            return Ok(with_passive_reply(
                event,
                event.reply_text(format!("自动准备 meme-generator 失败：{error:#}")),
            ));
        }
    }
    let response =
        handle_make(&bot, event, rest, state, &context, &config, explicit_prefix).await?;
    if explicit_prefix && matches!(response, PluginResponse::Continue) {
        return Ok(with_passive_reply(
            event,
            event.reply_text(format!(
                "没找到表情「{rest}」。发送「表情列表」查看全部表情，或「表情搜索 <词>」查找。"
            )),
        ));
    }
    Ok(response)
}

#[async_trait]
impl Plugin for Memes {
    fn describe(&self) -> PluginDescriptor {
        PluginDescriptor::new(
            PLUGIN_ID,
            PLUGIN_VERSION,
            "调用 meme-generator API 制作表情包，支持服务端全部模板",
        )
        .display_name("表情包制作")
        .event_filter(PluginEventFilter::MESSAGES)
        .config_fields(Config::get_schema())
    }

    async fn mount(&self, ctx: PluginContext) -> NuonoResult<MountedPlugin> {
        // 详情图默认素材随插件编译，但运行期只读 data/<插件>/assets。
        // 首次挂载时落盘一次；已有同名文件则保留用户替换的版本。
        if let Err(error) = ctx.assets().install("naiwa.png", NAIWA_PNG).await {
            tracing::warn!(error = %error, "安装内置 naiwa.png 失败，详情图将使用编译内置素材");
        }
        let state = self
            .state
            .get_or_init(|| Arc::new(MemesState::new(ctx.clone())))
            .clone();
        load_tag_settings(&state, &ctx).await;
        Ok(MountedPlugin::new()
            .with_group(build_commands(state.clone()))
            .with_lifecycle(MemesLifecycle { state }))
    }
}

register_plugin!(Memes);

#[cfg(test)]
fn response_payloads(response: PluginResponse) -> Vec<String> {
    let PluginResponse::Reply(action) = response else {
        return Vec::new();
    };
    let message = &action["params"]["message"];
    if let Some(segments) = message.as_array() {
        segments
            .iter()
            .map(|segment| nuono_plugin::serde_json::to_string(segment).unwrap())
            .collect()
    } else {
        vec![nuono_plugin::serde_json::to_string(message).unwrap()]
    }
}

#[cfg(test)]
#[allow(unused_variables)]
mod tests {
    use super::*;
    use crate::test_support::{fail_info, start_mock, start_mock_with};
    use nuono_plugin::serde_json::json;
    use nuono_plugin_test::{TestBot, TestHost, group_event};

    async fn loaded_plugin(
        api_url: &str,
    ) -> (TestHost, Memes, nuono_plugin_test::MountedTestPlugin) {
        let host = TestHost::new().unwrap();
        let plugin = Memes::default();
        let mounted = host
            .mount(&plugin, json!({"api_url": api_url}))
            .await
            .unwrap();
        (host, plugin, mounted)
    }

    async fn call_with_args(
        test: &TestBot,
        mounted: &nuono_plugin_test::MountedTestPlugin,
        command: &str,
        args: &str,
        raw_text: &str,
    ) {
        let raw = group_event(123, 456, raw_text);
        let event = Event::new(&raw);
        let data = MatchData::new(command.to_string()).with_args(args.to_string());
        test.call_command_with(mounted.mounted(), command, &event, data)
            .await
            .unwrap();
    }

    async fn call_private_with_args(
        test: &TestBot,
        mounted: &nuono_plugin_test::MountedTestPlugin,
        command: &str,
        args: &str,
        raw_text: &str,
    ) {
        let raw = json!({
            "post_type": "message",
            "message_type": "private",
            "user_id": 456,
            "self_id": 10000,
            "raw_message": raw_text,
            "message": [{"type": "text", "data": {"text": raw_text}}],
            "sender": {"user_id": 456, "nickname": "tester"}
        });
        let event = Event::new(&raw);
        let data = MatchData::new(command.to_string()).with_args(args.to_string());
        test.call_command_with(mounted.mounted(), command, &event, data)
            .await
            .unwrap();
    }

    async fn lifecycle_event(
        plugin: &nuono_plugin_test::MountedTestPlugin,
        raw: &Value,
    ) -> PluginResponse {
        let event = Event::new(raw);
        plugin
            .mounted()
            .lifecycle
            .as_ref()
            .expect("lifecycle mounted")
            .on_event(&event)
            .await
            .unwrap()
    }

    async fn call_make(test: &TestBot, plugin: &Memes, args: &str, raw_text: &str) -> Vec<String> {
        let raw = group_event(123, 456, raw_text);
        let event = Event::new(&raw);
        let context = plugin.context();
        let config = context.typed_config::<Config>().unwrap();
        let response = handle_make(
            test.bot(),
            &event,
            args,
            plugin.state(),
            &context,
            &config,
            false,
        )
        .await
        .unwrap();
        response_payloads(response)
    }

    fn image_messages(test: &TestBot) -> Vec<String> {
        test.sent_messages()
            .iter()
            .map(|message| nuono_plugin::serde_json::to_string(message).unwrap())
            .filter(|message| {
                message.contains("base64://") || message.contains("\"type\":\"image\"")
            })
            .collect()
    }

    #[tokio::test]
    async fn onebot_make_does_not_quote_the_user_message() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_private(789);
        let raw = json!({
            "platform": "onebot",
            "post_type": "message",
            "user_id": "789",
            "message_type": "private",
            "raw_message": "测试 上句",
            "self_id": 102679542,
            "message_id": "100"
        });
        let event = Event::new(&raw);
        let context = plugin.context();
        let config = context.typed_config::<Config>().unwrap();
        let response = handle_make(
            test.bot(),
            &event,
            "测试 上句",
            plugin.state(),
            &context,
            &config,
            true,
        )
        .await
        .unwrap();
        let PluginResponse::Reply(action) = response else {
            panic!("expected image reply");
        };
        assert_eq!(action["params"]["user_id"], "789");
        assert_eq!(action["params"]["message"][0]["type"], "image");
        // OneBot 直接发送，不生成 reply 段，也就不会引用用户触发消息。
        assert!(action.get("reply_current").is_none());
        assert!(action["params"].get("message_id").is_none());
    }

    #[tokio::test]
    async fn qq_official_make_keeps_passive_reply_context() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_private(789);
        let raw = json!({
            "platform": "qq_official",
            "post_type": "message",
            "user_id": "789BBEAE7C5853743BEDC07EEFF3B37E",
            "message_type": "private",
            "raw_message": "测试 上句",
            "self_id": 102679542,
            "msg_id": "qq-msg-1",
            "event_id": "qq-event-1"
        });
        let event = Event::new(&raw);
        let context = plugin.context();
        let config = context.typed_config::<Config>().unwrap();
        let response = handle_make(
            test.bot(),
            &event,
            "测试 上句",
            plugin.state(),
            &context,
            &config,
            true,
        )
        .await
        .unwrap();
        let PluginResponse::Reply(action) = response else {
            panic!("expected image reply");
        };
        assert_eq!(
            action["params"]["user_id"],
            "789BBEAE7C5853743BEDC07EEFF3B37E"
        );
        assert_eq!(action["params"]["message"][0]["type"], "image");
        // QQ 官方的 reply_current 表示被动回复（响应指令），不是可见引用；
        // 具体 msg_id/event_id 仍由宿主补齐，插件不手写平台字段。
        assert_eq!(action["reply_current"], true);
        assert!(action["params"].get("message_id").is_none());
        assert!(action["params"].get("event_id").is_none());
    }

    #[test]
    fn extracts_reply_images_from_unified_snapshot() {
        let raw = json!({
            "platform": "onebot",
            "message": [
                {
                    "type": "reply",
                    "data": {
                        "id": "2",
                        "text": "引用正文",
                        "images": ["https://example.invalid/quoted.png"]
                    }
                },
                {"type": "text", "data": {"text": "表情 要图"}}
            ]
        });
        let event = Event::new(&raw);
        assert_eq!(
            inputs::reply_image_sources(&event),
            vec!["https://example.invalid/quoted.png".to_string()]
        );
    }

    #[test]
    fn qq_official_reply_images_come_from_unified_snapshot() {
        let raw = json!({
            "platform": "qq_official",
            "message_type": "private",
            "message": [
                {
                    "type": "reply",
                    "data": {
                        "id": "REFIDX_quoted==",
                        "text": "被引用的声骸截图",
                        "sender_id": "member-quoted",
                        "images": ["https://multimedia.nt.qq.com.cn/quoted.png"]
                    }
                },
                {"type": "text", "data": {"text": "表情 要图"}}
            ],
            // 原生包故意不带 msg_elements，证明只读统一消息体。
            "raw": {"message_type": 103, "msg_elements": []}
        });
        let event = Event::new(&raw);
        assert_eq!(
            inputs::reply_image_sources(&event),
            vec!["https://multimedia.nt.qq.com.cn/quoted.png".to_string()]
        );
    }

    #[test]
    fn image_source_switches_are_respected() {
        let raw = json!({
            "message": [
                {
                    "type": "reply",
                    "data": {
                        "id": "2",
                        "text": "引用正文",
                        "images": ["https://example.invalid/quoted.png"]
                    }
                },
                {"type": "image", "data": {"url": "https://example.invalid/current.png"}}
            ]
        });
        let event = Event::new(&raw);
        assert!(inputs::ordered_image_sources(&event, false, false).is_empty());
        assert_eq!(
            inputs::ordered_image_sources(&event, false, true),
            vec!["https://example.invalid/current.png"]
        );
        assert_eq!(
            inputs::ordered_image_sources(&event, true, false),
            vec!["https://example.invalid/quoted.png"]
        );
    }

    #[test]
    fn reply_image_outranks_current_message_image() {
        let raw = json!({
            "message": [
                {
                    "type": "reply",
                    "data": {
                        "id": "2",
                        "images": ["https://example.invalid/quoted.png"]
                    }
                },
                {"type": "image", "data": {"url": "https://example.invalid/current.png"}}
            ]
        });
        let event = Event::new(&raw);
        let sources = inputs::ordered_image_sources(&event, true, true);
        assert_eq!(
            sources,
            vec![
                "https://example.invalid/quoted.png".to_string(),
                "https://example.invalid/current.png".to_string()
            ]
        );
    }

    #[test]
    fn image_reply_keeps_qq_openid_string() {
        let raw = json!({
            "user_id": "789BBEAE7C5853743BEDC07EEFF3B37E",
            "message_type": "private",
            "raw_message": "测试",
            "self_id": 102679542
        });
        let event = Event::new(&raw);
        let PluginResponse::Reply(action) = event.reply(MessageSegment::image("base64://AA=="))
        else {
            panic!("expected reply");
        };
        assert_eq!(
            action["params"]["user_id"],
            "789BBEAE7C5853743BEDC07EEFF3B37E"
        );
        assert_eq!(action["params"]["message_type"], "private");
    }

    #[test]
    fn naiwa_asset_is_valid() {
        assert!(image::load_from_memory(NAIWA_PNG).is_ok());
    }

    #[tokio::test]
    async fn naiwa_asset_is_installed_on_mount() {
        let (_host, _plugin, mounted) = loaded_plugin("http://127.0.0.1:2233").await;
        let bytes = mounted
            .context()
            .assets()
            .read("naiwa.png")
            .await
            .expect("挂载后应能读取详情图素材");
        assert_eq!(&*bytes, NAIWA_PNG);
    }

    #[test]
    fn config_declaration_is_valid() {
        nuono_plugin::config_validation::validate_config_fields(&Config::get_schema()).unwrap();
        let config = Config::from_value(&json!({})).unwrap();
        assert_eq!(config.api_url, "http://127.0.0.1:2233");
        assert_eq!(config.timeout_secs, 60);
        assert_eq!(config.api_type, "auto");
        assert_eq!(config.command_prefix, "");
        assert!(config.allow_message_images);
        assert!(config.allow_reply_images);
        assert!(config.enable_text_memes);
        assert!(config.enable_image_memes);
        assert!(config.enable_mixed_memes);
        assert_eq!(config.blocked_words, "傻逼");
    }

    #[tokio::test]
    async fn commands_are_registered() {
        let (_host, _plugin, mounted) = loaded_plugin("http://127.0.0.1:2233").await;
        let names = mounted
            .mounted()
            .commands
            .iter()
            .map(|command| command.name.clone())
            .collect::<Vec<_>>();
        for name in [
            "表情列表",
            "表情详情",
            "表情搜索",
            "随机表情",
            "表情更新",
            "表情用法",
            "表情帮助",
            "禁用标签",
            "启用标签",
            "标签列表",
        ] {
            assert!(names.iter().any(|item| item == name), "missing {name}");
        }
    }

    #[tokio::test]
    async fn disables_and_enables_memes_by_tag() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_private(456);

        call_private_with_args(&test, &mounted, "标签列表", "", "标签列表").await;
        assert_eq!(image_messages(&test).len(), 1);

        test.clear();
        call_private_with_args(&test, &mounted, "禁用标签", "文字", "禁用标签 文字").await;
        assert!(
            test.sent_texts()
                .iter()
                .any(|text| text.contains("已禁用标签"))
        );

        test.clear();
        call_private_with_args(&test, &mounted, "表情列表", "", "表情列表").await;
        assert_eq!(image_messages(&test).len(), 1);

        let payloads = call_make(&test, &plugin, "测试 上句", "测试 上句").await;
        assert!(payloads.is_empty());

        test.clear();
        call_private_with_args(&test, &mounted, "启用标签", "文字", "启用标签 文字").await;
        assert!(
            test.sent_texts()
                .iter()
                .any(|text| text.contains("已启用标签"))
        );
    }

    #[tokio::test]
    async fn meme_type_switches_filter_templates() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let context = plugin.context();
        let config = context.typed_config::<Config>().unwrap();
        let infos = load_infos(plugin.state(), &context, &config).await.unwrap();
        assert!(infos.iter().any(|info| meme_kind(info) == "纯文字表情"));
        assert!(infos.iter().any(|info| meme_kind(info) == "纯图片表情"));

        let mut without_text = config.clone();
        without_text.enable_text_memes = false;
        let visible = visible_infos(plugin.state(), infos.as_slice(), &without_text);
        assert!(!visible.iter().any(|info| info.key == "test"));
        assert!(visible.iter().any(|info| info.key == "needimage"));

        let mut without_image = config;
        without_image.enable_image_memes = false;
        let visible = visible_infos(plugin.state(), infos.as_slice(), &without_image);
        assert!(visible.iter().any(|info| info.key == "test"));
        assert!(!visible.iter().any(|info| info.key == "needimage"));
    }

    #[tokio::test]
    async fn blocks_blacklisted_text_without_drawing() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        let payloads = call_make(&test, &plugin, "测试 傻逼", "测试 傻逼").await;
        assert!(payloads.iter().any(|payload| payload.contains("违禁词")));
        assert!(
            !mock
                .requests()
                .iter()
                .any(|request| request.path == "/memes/test")
        );
    }

    #[tokio::test]
    async fn disables_and_enables_single_meme() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_private(456);

        call_private_with_args(&test, &mounted, "禁用表情", "测试", "禁用表情 测试").await;
        assert!(
            test.sent_texts()
                .iter()
                .any(|text| text.contains("已禁用表情"))
        );

        let payloads = call_make(&test, &plugin, "测试 上句", "测试 上句").await;
        assert!(payloads.is_empty());

        test.clear();
        call_private_with_args(&test, &mounted, "启用表情", "测试", "启用表情 测试").await;
        assert!(
            test.sent_texts()
                .iter()
                .any(|text| text.contains("已启用表情"))
        );
    }

    #[tokio::test]
    async fn disable_and_enable_accept_multiple_tags_and_memes() {
        let mock = start_mock().await;
        let (_host, _plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_private(456);

        call_private_with_args(
            &test,
            &mounted,
            "禁用标签",
            "文字, 图片",
            "禁用标签 文字, 图片",
        )
        .await;
        let texts = test.sent_texts();
        assert!(texts.iter().any(|text| {
            text.contains("已禁用标签") && text.contains("文字") && text.contains("图片")
        }));

        test.clear();
        call_private_with_args(
            &test,
            &mounted,
            "启用标签",
            "文字 图片",
            "启用标签 文字 图片",
        )
        .await;
        let texts = test.sent_texts();
        assert!(texts.iter().any(|text| {
            text.contains("已启用标签") && text.contains("文字") && text.contains("图片")
        }));

        test.clear();
        call_private_with_args(
            &test,
            &mounted,
            "禁用表情",
            "测试, 要图",
            "禁用表情 测试, 要图",
        )
        .await;
        let texts = test.sent_texts();
        assert!(texts.iter().any(|text| {
            text.contains("已禁用表情") && text.contains("测试") && text.contains("要图")
        }));

        test.clear();
        call_private_with_args(
            &test,
            &mounted,
            "启用表情",
            "测试 要图",
            "启用表情 测试 要图",
        )
        .await;
        let texts = test.sent_texts();
        assert!(texts.iter().any(|text| {
            text.contains("已启用表情") && text.contains("测试") && text.contains("要图")
        }));
    }

    #[tokio::test]
    async fn enable_meme_overrides_tag_until_tag_disabled_again() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_private(456);

        call_private_with_args(&test, &mounted, "禁用标签", "文字", "禁用标签 文字").await;
        assert!(
            test.sent_texts()
                .iter()
                .any(|text| text.contains("已禁用标签"))
        );
        let payloads = call_make(&test, &plugin, "测试 上句", "测试 上句").await;
        assert!(payloads.is_empty());

        test.clear();
        call_private_with_args(&test, &mounted, "启用表情", "测试", "启用表情 测试").await;
        assert!(test.sent_texts().iter().any(|text| {
            text.contains("已启用表情") && text.contains("覆盖标签禁用")
        }));
        let payloads = call_make(&test, &plugin, "测试 上句", "测试 上句").await;
        assert_eq!(payloads.len(), 1, "单独启用后应能制作");

        test.clear();
        // 标签此前已经禁用；再次禁用必须仍然压过「启用表情」。
        call_private_with_args(&test, &mounted, "禁用标签", "文字", "禁用标签 文字").await;
        assert!(test.sent_texts().iter().any(|text| {
            text.contains("已处于禁用状态") && text.contains("单独启用覆盖")
        }));
        let payloads = call_make(&test, &plugin, "测试 上句", "测试 上句").await;
        assert!(payloads.is_empty(), "再次禁用标签后应重新禁用被放行的表情");
    }

    #[test]
    fn strips_leading_media_and_reply_placeholders() {
        let empty = json!({});
        let empty_event = Event::new(&empty);
        for (raw, expected) in [
            ("[图片]对称", "对称"),
            ("[图片] 对称", "对称"),
            ("[回复]对称", "对称"),
            ("[回复:-1717396214]对称", "对称"),
            ("[CQ:reply,id=-1]对称", "对称"),
            ("[文件:图片.png]对称", "对称"),
            ("[图片][回复]对称", "对称"),
            ("[自定义占位]对称", "对称"),
            ("[a][b]对称", "对称"),
        ] {
            assert_eq!(
                strip_leading_placeholders(&empty_event, raw),
                expected,
                "{raw}"
            );
        }
        assert_eq!(
            strip_leading_placeholders(&empty_event, "普通文字"),
            "普通文字"
        );

        let at_raw = json!({
            "raw_message": "@1550187139 对称",
            "message": [
                {"type": "at", "data": {"qq": "1550187139"}},
                {"type": "text", "data": {"text": " 对称"}}
            ]
        });
        let at_event = Event::new(&at_raw);
        for raw in [
            "@1550187139 对称",
            "[回复]@1550187139 对称",
            "<@1550187139> 对称",
        ] {
            assert_eq!(strip_leading_placeholders(&at_event, raw), "对称", "{raw}");
        }

        let spoofed = json!({
            "raw_message": "@1550187139 对称",
            "message": [{"type": "text", "data": {"text": "@1550187139 对称"}}]
        });
        assert_eq!(
            strip_leading_placeholders(&Event::new(&spoofed), "@1550187139 对称"),
            "@1550187139 对称",
            "手打 @ID 不是真实 at 时不应剥离"
        );
    }

    #[test]
    fn strips_placeholders_and_mention_markup_from_text() {
        for (raw, expected) in [
            ("鸡[at 1111]", "鸡"),
            ("鸡[at 1111]好吃", "鸡好吃"),
            ("[at 1111]", ""),
            ("[图片][回复]你好", "你好"),
            ("[CQ:at,qq=1111]你好", "你好"),
            ("[文件:图片.png]你好", "你好"),
            ("【方括号】保留", "【方括号】保留"),
            ("未闭合[", "未闭合["),
        ] {
            assert_eq!(strip_message_placeholders(raw), expected, "{raw}");
        }

        let mentioned = vec!["1111".to_string()];
        for (raw, expected) in [
            ("鸡@1111好吃", "鸡好吃"),
            ("鸡<@1111>好吃", "鸡好吃"),
            ("鸡<@!1111>好吃", "鸡好吃"),
            ("鸡@11112", "鸡@11112"),
            ("手打@9999", "手打@9999"),
        ] {
            assert_eq!(strip_mention_markup(raw, &mentioned), expected, "{raw}");
        }
        assert_eq!(
            strip_mention_markup("鸡@all好吃", &["all".to_string()]),
            "鸡好吃"
        );
    }

    #[test]
    fn parses_at_placeholders() {
        assert_eq!(inputs::at_ids_in_text("鸡[at 1111]"), vec!["1111"]);
        assert_eq!(inputs::at_ids_in_text("[CQ:at,qq=222]鸡"), vec!["222"]);
        assert_eq!(
            inputs::at_ids_in_text("[at 1][CQ:at,qq=2][图片]"),
            vec!["1", "2"]
        );
        assert!(inputs::at_ids_in_text("[图片][回复]").is_empty());
        assert!(inputs::at_ids_in_text("[attach]").is_empty());
        assert!(inputs::at_ids_in_text("[CQ:at,qq=all]").is_empty());
    }

    #[test]
    fn usage_stats_roll_yesterday_at_day_boundary() {
        let mut usage = UsageStats {
            day: 100,
            today: 3,
            ..UsageStats::default()
        };
        usage.roll(101);
        assert_eq!(usage.today, 0);
        assert_eq!(usage.yesterday, 3);

        usage.today = 2;
        usage.roll(105);
        assert_eq!(usage.today, 0);
        assert_eq!(usage.yesterday, 0, "跨过一整天后不把旧数据当作昨日");
    }

    #[tokio::test]
    async fn status_metrics_include_available_and_usage() {
        let mock = start_mock().await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let context = plugin.context();
        let config = context.typed_config::<Config>().unwrap();
        let infos = load_infos(plugin.state(), &context, &config).await.unwrap();
        assert_eq!(infos.len(), 2);

        let test = TestBot::new().in_private(456);
        let payloads = call_make(&test, &plugin, "测试 上句", "测试 上句").await;
        assert_eq!(payloads.len(), 1);

        let metrics = status_metrics_impl(plugin.state());
        let value = |label: &str| -> String {
            metrics
                .iter()
                .find(|metric| metric.label == label)
                .map(|metric| metric.value.clone())
                .unwrap_or_else(|| panic!("缺少指标 {label}"))
        };
        assert_eq!(value("可用表情"), "2");
        assert_eq!(value("今日使用"), "1");
        assert_eq!(value("昨日使用"), "0");
    }

    #[tokio::test]
    async fn lists_service_keywords() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        let raw = group_event(123, 456, "表情列表");
        test.call_command(mounted.mounted(), "表情列表", &raw)
            .await
            .unwrap();

        let images = image_messages(&test);
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://iVBORw0KGgo"));

        test.clear();
        let raw = group_event(123, 456, "表情帮助");
        test.call_command(mounted.mounted(), "表情帮助", &raw)
            .await
            .unwrap();
        assert_eq!(image_messages(&test).len(), 1);
    }

    #[tokio::test]
    async fn generates_text_meme_and_sends_texts() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        let images = call_make(&test, &plugin, "测试 上句 下句", "测试 上句 下句").await;
        assert_eq!(images.len(), 1);
        assert!(
            images[0].contains("base64://iVBORw0KGgo"),
            "expected PNG image, got {}",
            images[0]
        );

        let requests = mock.requests();
        let generate = requests
            .iter()
            .find(|request| request.path == "/memes/test")
            .expect("generate request");
        let body = generate.body.as_ref().unwrap();
        assert_eq!(body["texts"], json!(["上句", "下句"]));
        assert_eq!(body["images"], json!([]));
    }

    #[tokio::test]
    async fn parses_template_option_into_generate_payload() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        call_make(
            &test,
            &plugin,
            "测试 --mood happy 上句 下句",
            "测试 --mood happy 上句 下句",
        )
        .await;

        let requests = mock.requests();
        let generate = requests
            .iter()
            .find(|request| request.path == "/memes/test")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["options"],
            json!({"mood": "happy"})
        );
        assert_eq!(
            generate.body.as_ref().unwrap()["texts"],
            json!(["上句", "下句"])
        );
    }

    #[tokio::test]
    async fn parses_bare_template_option_into_generate_payload() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        call_make(
            &test,
            &plugin,
            "测试 mood happy 上句 下句",
            "测试 mood happy 上句 下句",
        )
        .await;

        let requests = mock.requests();
        let generate = requests
            .iter()
            .find(|request| request.path == "/memes/test")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["options"],
            json!({"mood": "happy"})
        );
        assert_eq!(
            generate.body.as_ref().unwrap()["texts"],
            json!(["上句", "下句"])
        );
    }

    #[tokio::test]
    async fn shortcut_matches_and_sets_options() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        call_make(&test, &plugin, "开心测试 上句", "开心测试 上句").await;

        let requests = mock.requests();
        let generate = requests
            .iter()
            .find(|request| request.path == "/memes/test")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["options"],
            json!({"mood": "happy"})
        );
        assert_eq!(generate.body.as_ref().unwrap()["texts"], json!(["上句"]));
    }

    #[tokio::test]
    async fn detail_lists_options_and_shortcuts() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        call_with_args(&test, &mounted, "表情详情", "测试", "表情详情 测试").await;
        let text = &test.sent_texts()[0];
        assert!(text.contains("--mood"), "{text}");
        assert!(text.contains("开心测试"), "{text}");
    }

    #[tokio::test]
    async fn uses_default_text_when_missing() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        let images = call_make(&test, &plugin, "测试", "测试").await;
        assert_eq!(images.len(), 1);
        let requests = mock.requests();
        let generate = requests
            .iter()
            .find(|request| request.path == "/memes/test")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["texts"],
            json!(["默认文字"])
        );
    }

    #[tokio::test]
    async fn detail_sends_preview_image() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        call_with_args(&test, &mounted, "表情详情", "要图", "表情详情 要图").await;
        assert!(
            test.sent_texts()
                .iter()
                .any(|text| text.contains("要图") && text.contains("图片：1 张"))
        );
        assert_eq!(image_messages(&test).len(), 1);
    }

    #[tokio::test]
    async fn reports_missing_image_without_calling_generate() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        let payloads = call_make(&test, &plugin, "要图", "要图").await;
        assert!(
            payloads
                .iter()
                .any(|payload| payload.contains("需要 1 张图片"))
        );
        assert!(
            mock.requests()
                .iter()
                .all(|request| request.path != "/memes/needimage")
        );
    }

    #[tokio::test]
    async fn reports_remote_api_error_message() {
        let mock = start_mock_with(vec![fail_info()]).await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        let texts = call_make(&test, &plugin, "错误", "错误").await;
        assert!(
            texts.iter().any(|text| text.contains("文字数量不符")),
            "got {texts:?}"
        );
    }

    #[tokio::test]
    async fn refresh_updates_cache_and_reports_version() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        let raw = group_event(123, 456, "表情更新");
        test.call_command(mounted.mounted(), "表情更新", &raw)
            .await
            .unwrap();

        let text = &test.sent_texts()[0];
        assert!(text.contains("表情已更新：2 个"));
        assert!(text.contains("test-1.0"));
    }

    #[tokio::test]
    async fn search_lists_service_results() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        call_with_args(&test, &mounted, "表情搜索", "测试", "表情搜索 测试").await;

        let text = &test.sent_texts()[0];
        assert!(text.contains("找到 1 个相关表情"));
        assert!(text.contains("测试（test）"));
    }

    #[tokio::test]
    async fn random_meme_returns_an_image() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        call_with_args(&test, &mounted, "随机表情", "一句话", "随机表情 一句话").await;

        assert_eq!(image_messages(&test).len(), 1);
    }

    #[test]
    fn image_operation_parsers() {
        assert_eq!(parse_crop_bounds("0,0,100,100"), Some((0, 0, 100, 100)));
        assert_eq!(parse_crop_size("2:1", 200, 100), Some((200, 100)));
        assert_eq!(parse_gif_duration("20fps", None), Some(0.05));
        assert_eq!(parse_gif_duration("0.5x", Some(0.1)), Some(0.2));
        assert_eq!(parse_gif_duration("50%", Some(0.1)), Some(0.2));
        assert_eq!(parse_gif_duration("100ms", None), Some(0.1));
        assert!(parse_gif_duration("bad", None).is_none());
    }

    #[test]
    fn command_prefix_helpers() {
        assert_eq!(
            strip_command_prefix("表情爱丽丝说 你好", "表情"),
            Some("爱丽丝说 你好")
        );
        assert_eq!(
            strip_command_prefix("表情 爱丽丝说", "表情"),
            Some("爱丽丝说")
        );
        assert_eq!(
            strip_command_prefix("爱丽丝说 你好", ""),
            Some("爱丽丝说 你好")
        );
        assert!(strip_command_prefix("爱丽丝说", "表情").is_none());
        assert!(is_reserved_command("表情列表"));
        assert!(is_reserved_command("禁用标签 <米哈游>"));
        assert!(is_reserved_command("禁用标签<米哈游>"));
        assert!(is_reserved_command("图片操作"));
        assert!(!is_reserved_command("表情列表页"));
        assert_eq!(parse_tags("<米哈游>"), vec!["米哈游"]);
        assert_eq!(parse_tags("米哈游, 原神"), vec!["米哈游", "原神"]);
    }

    #[tokio::test]
    async fn reserved_command_is_not_stolen_by_direct_handler() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let raw = group_event(123, 456, "表情列表");
        let response = lifecycle_event(&mounted, &raw).await;
        assert!(matches!(response, PluginResponse::Continue));
    }

    #[tokio::test]
    async fn reserved_image_commands_are_not_stolen() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        for command in ["灰度", "灰度化"] {
            let raw = group_event(123, 456, command);
            let response = lifecycle_event(&mounted, &raw).await;
            assert!(
                matches!(response, PluginResponse::Continue),
                "{command} 不应被直接绘制处理器拦截"
            );
        }
    }

    #[test]
    fn text_and_query_helpers() {
        assert_eq!(split_texts(" 上 下 第三 "), vec!["上", "下", "第三"]);
        assert_eq!(range_text(1, 1), "1");
        assert_eq!(range_text(0, 2), "0~2");
        assert_eq!(count_range(0, 0, "张"), "不需要");
        assert_eq!(count_range(1, 2, "段"), "1~2 段");
    }

    #[test]
    fn raw_message_image_sources_are_collected() {
        let raw = json!({
            "message": [
                {"type": "text", "data": {"text": "表情 测试"}},
                {"type": "image", "data": {"file": "base64://abc"}},
                {"type": "image", "data": {"url": "https://example.test/a.png"}}
            ]
        });
        let event = Event::new(&raw);
        assert_eq!(
            inputs::current_image_sources(&event),
            vec!["base64://abc", "https://example.test/a.png"]
        );
    }
}

#[cfg(test)]
#[allow(unused_variables)]
mod live_tests {
    use super::*;
    use nuono_plugin::serde_json::json;
    use nuono_plugin_test::{TestBot, TestHost, group_event};

    #[tokio::test]
    #[ignore = "需要 MEME_GENERATOR_BINARY 指向已下载的 meme 可执行文件"]
    async fn live_auto_install_starts_and_stops_binary() {
        let Ok(source) = std::env::var("MEME_GENERATOR_BINARY") else {
            return;
        };
        let host = TestHost::new().unwrap();
        let plugin = Memes::default();
        let mounted = host
            .mount(
                &plugin,
                json!({"api_url": "http://127.0.0.1:2244", "auto_install": true}),
            )
            .await
            .unwrap();
        let context = mounted.context().clone();

        let root = context.data_dir().join("meme-generator");
        let home = root.join("home");
        std::fs::create_dir_all(home.join("images")).unwrap();
        std::fs::create_dir_all(home.join("fonts")).unwrap();
        std::fs::write(
            home.join(".nuono-resources-ready"),
            generator::FALLBACK_VERSION,
        )
        .unwrap();
        let binary_name = if cfg!(windows) { "meme.exe" } else { "meme" };
        std::fs::copy(source, root.join(binary_name)).unwrap();

        let config = context.typed_config::<Config>().unwrap();
        generator::ensure(&plugin.state().generator, &context, &config)
            .await
            .unwrap();
        let http = nuono_plugin::PluginHttpClient::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build();
        let api = api::MemeApi::new("http://127.0.0.1:2244", http).unwrap();
        assert_eq!(api.version().await.unwrap().trim(), "0.2.3");
        generator::stop(&plugin.state().generator).await;
    }

    #[tokio::test]
    #[ignore = "需要本机 2233 端口运行 meme-generator"]
    async fn live_service_lists_and_generates() {
        let api_url =
            std::env::var("MEMES_LIVE_URL").unwrap_or_else(|_| "http://127.0.0.1:2233".into());
        let host = TestHost::new().unwrap();
        let plugin = Memes::default();
        let mounted = host
            .mount(&plugin, json!({"api_url": api_url}))
            .await
            .unwrap();
        let context = mounted.context().clone();
        let test = TestBot::new().in_group(123);

        let raw = group_event(123, 456, "表情列表");
        test.call_command(mounted.mounted(), "表情列表", &raw)
            .await
            .unwrap();
        let list_images = test.sent_messages();
        assert_eq!(list_images.len(), 1);
        assert!(
            nuono_plugin::serde_json::to_string(&list_images[0])
                .unwrap()
                .contains("base64://iVBORw0KGgo")
        );

        test.clear();
        let raw = group_event(123, 456, "anan_say 插件测试");
        let event = Event::new(&raw);
        let context = plugin.context();
        let config = context.typed_config::<Config>().unwrap();
        let response = handle_make(
            test.bot(),
            &event,
            "anan_say 插件测试",
            plugin.state(),
            &context,
            &config,
            false,
        )
        .await
        .unwrap();
        let images = response_payloads(response);
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://iVBORw0KGgo"), "{}", images[0]);
    }
}

#[cfg(test)]
#[allow(unused_variables)]
mod input_tests {
    use super::*;
    use crate::test_support::{sample_png, start_mock, start_mock_with};
    use base64::engine::general_purpose::STANDARD;
    use nuono_plugin::RuntimeBotRoute;
    use nuono_plugin::domain::{
        BotIdentity, ConversationRef, DomainEvent, DomainEventKind, DomainMessage, FileSource,
        IdentityKind, IdentityRef, IdentityScheme, MessageSegment, Platform,
    };
    use nuono_plugin::serde_json::json;
    use nuono_plugin_test::{TestBot, TestHost, group_event};

    async fn loaded_plugin(
        api_url: &str,
    ) -> (TestHost, Memes, nuono_plugin_test::MountedTestPlugin) {
        let host = TestHost::new().unwrap();
        let plugin = Memes::default();
        let mounted = host
            .mount(&plugin, json!({"api_url": api_url}))
            .await
            .unwrap();
        (host, plugin, mounted)
    }

    fn onebot_domain(segments: Vec<MessageSegment>, text: &str) -> (Value, DomainEvent) {
        let actor = IdentityRef::new(
            Platform::OneBot,
            IdentityKind::User,
            IdentityScheme::Numeric,
            "456",
            None::<String>,
        )
        .unwrap();
        let bot = BotIdentity::new(
            "test-instance",
            IdentityRef::new(
                Platform::OneBot,
                IdentityKind::Bot,
                IdentityScheme::Numeric,
                "10000",
                None::<String>,
            )
            .unwrap(),
            None,
        )
        .unwrap();
        let raw = json!({
            "post_type": "message",
            "message_type": "private",
            "platform": "onebot",
            "self_id": "10000",
            "route": {
                "platform": "onebot",
                "instance_id": "test-instance",
                "bot_self_id": "10000"
            },
            "user_id": "456",
            "message_id": "1",
            "raw_message": text,
            "sender": {"user_id": "456", "nickname": "发起人"}
        });
        let message = DomainMessage::new("1", segments, actor.clone(), raw.clone()).unwrap();
        let conversation = ConversationRef::direct(actor.clone(), None).unwrap();
        let timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let domain = DomainEvent::new(
            "test-event-1",
            timestamp,
            timestamp,
            bot,
            Some(actor),
            Some(conversation),
            DomainEventKind::Message(message),
            raw.clone(),
        )
        .unwrap();
        (raw, domain)
    }

    fn connected_test() -> TestBot {
        let test = TestBot::new().in_private(456);
        test.connect_route(RuntimeBotRoute::new("onebot", "test-instance", "10000"));
        test
    }

    async fn run_meme(
        test: &TestBot,
        plugin: &Memes,
        raw: &Value,
        domain: &DomainEvent,
    ) -> Vec<String> {
        run_meme_with_args(test, plugin, raw, domain, "要图").await
    }

    async fn run_meme_with_args(
        test: &TestBot,
        plugin: &Memes,
        raw: &Value,
        domain: &DomainEvent,
        args: &str,
    ) -> Vec<String> {
        let event = Event::with_domain(raw, Some(domain));
        let context = plugin.context();
        let config = context.typed_config::<Config>().unwrap();
        let response = handle_make(
            test.bot(),
            &event,
            args,
            plugin.state(),
            &context,
            &config,
            false,
        )
        .await
        .unwrap();
        crate::response_payloads(response)
    }

    #[tokio::test]
    async fn missing_image_uses_sender_avatar() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let mut test = connected_test();
        test.push_reply(json!({
            "status": "available",
            "base64": STANDARD.encode(sample_png())
        }));
        let (raw, domain) = onebot_domain(vec![MessageSegment::text("表情 要图")], "表情 要图");

        let images = run_meme(&test, &plugin, &raw, &domain).await;
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://iVBORw0KGgo"));
        assert!(
            mock.requests()
                .iter()
                .any(|request| request.path == "/memes/needimage")
        );
    }

    #[tokio::test]
    async fn direct_image_download_fallback_works() {
        let mock = start_mock().await;
        let host = TestHost::new().unwrap();
        let plugin = Memes::default();
        let mounted = host
            .mount(&plugin, json!({"api_url": mock.base_url}))
            .await
            .unwrap();
        let context = mounted.context().clone();
        let bytes =
            inputs::download_image_direct(&context, &format!("{}/image/result", mock.base_url))
                .await
                .unwrap();
        assert_eq!(bytes, sample_png());
    }

    #[tokio::test]
    async fn at_user_uses_avatar_as_image() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let mut test = connected_test();
        test.push_reply(json!({
            "status": "available",
            "base64": STANDARD.encode(sample_png())
        }));
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::text("表情 要图"),
                MessageSegment::At {
                    user_id: "789".to_string(),
                },
            ],
            "表情 要图",
        );

        let images = run_meme(&test, &plugin, &raw, &domain).await;
        assert_eq!(images.len(), 1);
        let actions = test.actions();
        let avatar = actions
            .iter()
            .find(|action| action["action"] == "read_user_avatar")
            .expect("avatar request");
        assert_eq!(avatar["params"]["identity"]["value"], "789");
    }

    #[tokio::test]
    async fn at_placeholder_is_not_passed_as_meme_text() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let mut test = connected_test();
        test.push_reply(json!({
            "status": "available",
            "base64": STANDARD.encode(sample_png())
        }));
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 测试鸡[at 789]")],
            "表情 测试鸡[at 789]",
        );

        let images = run_meme_with_args(&test, &plugin, &raw, &domain, "测试鸡[at 789]").await;
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://"), "{}", images[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/test")
            .expect("generate request");
        let texts = &generate.body.as_ref().unwrap()["texts"];
        assert_eq!(texts, &json!(["鸡"]));
        assert!(!texts.to_string().contains("at"), "{texts}");
        assert!(!texts.to_string().contains("789"), "{texts}");
    }

    #[tokio::test]
    async fn at_placeholder_uses_avatar_as_image() {
        let info = json!({
            "key": "both",
            "params": {
                "min_images": 1,
                "max_images": 1,
                "min_texts": 1,
                "max_texts": 1,
                "default_texts": [],
                "options": []
            },
            "keywords": ["图文"],
            "tags": []
        });
        let mock = start_mock_with(vec![info]).await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let mut test = connected_test();
        test.push_reply(json!({
            "status": "available",
            "base64": STANDARD.encode(sample_png())
        }));
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 图文你好[CQ:at,qq=789]")],
            "表情 图文你好[CQ:at,qq=789]",
        );

        let images =
            run_meme_with_args(&test, &plugin, &raw, &domain, "图文你好[CQ:at,qq=789]").await;
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://"), "{}", images[0]);
        let avatar = test
            .actions()
            .into_iter()
            .find(|action| action["action"] == "read_user_avatar")
            .expect("avatar request");
        assert_eq!(avatar["params"]["identity"]["value"], "789");
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/both")
            .expect("generate request");
        assert_eq!(generate.body.as_ref().unwrap()["texts"], json!(["你好"]));
    }

    fn text_meme_info() -> Value {
        json!({
            "key": "say",
            "params": {
                "min_images": 0,
                "max_images": 0,
                "min_texts": 1,
                "max_texts": 1,
                "default_texts": [],
                "options": []
            },
            "keywords": ["说说"],
            "tags": []
        })
    }

    #[tokio::test]
    async fn text_meme_falls_back_to_mentioned_nickname() {
        let mock = start_mock_with(vec![text_meme_info()]).await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let mut test = connected_test();
        test.push_reply(json!({
            "status": "ok",
            "retcode": 0,
            "data": {"user_id": 789, "nickname": "小明", "card": ""}
        }));
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::text("表情 说说"),
                MessageSegment::At {
                    user_id: "789".to_string(),
                },
            ],
            "表情 说说[at 789]",
        );

        let images = run_meme_with_args(&test, &plugin, &raw, &domain, "说说[at 789]").await;
        assert_eq!(images.len(), 1);
        let lookup = test
            .actions()
            .into_iter()
            .find(|action| action["action"] == "get_stranger_info")
            .expect("nickname lookup");
        assert_eq!(lookup["params"]["user_id"], 789);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/say")
            .expect("generate request");
        assert_eq!(generate.body.as_ref().unwrap()["texts"], json!(["小明"]));
    }

    #[tokio::test]
    async fn text_meme_falls_back_to_sender_nickname() {
        let mock = start_mock_with(vec![text_meme_info()]).await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let mut test = connected_test();
        test.push_reply(Value::Null);
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::text("表情 说说"),
                MessageSegment::At {
                    user_id: "789".to_string(),
                },
            ],
            "表情 说说[at 789]",
        );

        let images = run_meme_with_args(&test, &plugin, &raw, &domain, "说说[at 789]").await;
        assert_eq!(images.len(), 1);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/say")
            .expect("generate request");
        assert_eq!(generate.body.as_ref().unwrap()["texts"], json!(["发起人"]));
    }

    fn two_text_meme_info() -> Value {
        json!({
            "key": "twoline",
            "params": {
                "min_images": 0,
                "max_images": 0,
                "min_texts": 2,
                "max_texts": 2,
                "default_texts": ["Blue", "Archive"],
                "options": []
            },
            "keywords": ["双行"],
            "tags": []
        })
    }

    fn multi_text_meme_info(key: &str, keyword: &str, min_texts: usize, max_texts: usize) -> Value {
        json!({
            "key": key,
            "params": {
                "min_images": 0,
                "max_images": 0,
                "min_texts": min_texts,
                "max_texts": max_texts,
                "default_texts": [],
                "options": []
            },
            "keywords": [keyword],
            "tags": []
        })
    }

    #[tokio::test]
    async fn partial_text_is_not_padded_with_nickname() {
        let mock = start_mock_with(vec![two_text_meme_info()]).await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) =
            onebot_domain(vec![MessageSegment::text("表情 双行 鸣")], "表情 双行 鸣");

        let payloads = run_meme_with_args(&test, &plugin, &raw, &domain, "双行 鸣").await;
        assert_eq!(payloads.len(), 1);
        assert!(
            payloads[0].contains("需要 2 段文字") && payloads[0].contains("当前 1 段"),
            "缺一段时应提示段数，而不是补昵称: {}",
            payloads[0]
        );
        assert!(
            mock.requests()
                .iter()
                .all(|request| request.path != "/memes/twoline"),
            "缺文字时不应请求生成"
        );
    }

    #[tokio::test]
    async fn space_separates_texts() {
        let mock = start_mock_with(vec![two_text_meme_info()]).await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 双行 鸣 潮")],
            "表情 双行 鸣 潮",
        );

        let payloads = run_meme_with_args(&test, &plugin, &raw, &domain, "双行 鸣 潮").await;
        assert_eq!(payloads.len(), 1);
        assert!(payloads[0].contains("base64://"), "{}", payloads[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/twoline")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["texts"],
            json!(["鸣", "潮"])
        );
    }

    #[tokio::test]
    async fn three_texts_split_at_two_spaces() {
        let mock = start_mock_with(vec![multi_text_meme_info("threeline", "三行", 3, 3)]).await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 三行 甲 乙 丙 丁")],
            "表情 三行 甲 乙 丙 丁",
        );

        let payloads = run_meme_with_args(&test, &plugin, &raw, &domain, "三行 甲 乙 丙 丁").await;
        assert_eq!(payloads.len(), 1);
        assert!(payloads[0].contains("base64://"), "{}", payloads[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/threeline")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["texts"],
            json!(["甲", "乙", "丙 丁"])
        );
    }

    #[tokio::test]
    async fn range_splits_up_to_max_texts() {
        let mock = start_mock_with(vec![multi_text_meme_info("rangeline", "四行", 2, 4)]).await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 四行 甲 乙 丙 丁 戊")],
            "表情 四行 甲 乙 丙 丁 戊",
        );

        let payloads =
            run_meme_with_args(&test, &plugin, &raw, &domain, "四行 甲 乙 丙 丁 戊").await;
        assert_eq!(payloads.len(), 1);
        assert!(payloads[0].contains("base64://"), "{}", payloads[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/rangeline")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["texts"],
            json!(["甲", "乙", "丙", "丁 戊"])
        );
    }

    #[tokio::test]
    async fn pipe_is_literal_text() {
        let mock = start_mock_with(vec![text_meme_info()]).await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 说说 你|好")],
            "表情 说说 你|好",
        );

        let payloads = run_meme_with_args(&test, &plugin, &raw, &domain, "说说 你|好").await;
        assert_eq!(payloads.len(), 1);
        assert!(payloads[0].contains("base64://"), "{}", payloads[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/say")
            .expect("generate request");
        assert_eq!(generate.body.as_ref().unwrap()["texts"], json!(["你|好"]));
    }

    #[tokio::test]
    async fn extra_words_stay_in_last_text() {
        let mock = start_mock_with(vec![two_text_meme_info()]).await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 双行 鸣 潮 好")],
            "表情 双行 鸣 潮 好",
        );

        let payloads = run_meme_with_args(&test, &plugin, &raw, &domain, "双行 鸣 潮 好").await;
        assert_eq!(payloads.len(), 1);
        assert!(payloads[0].contains("base64://"), "{}", payloads[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/twoline")
            .expect("generate request");
        assert_eq!(
            generate.body.as_ref().unwrap()["texts"],
            json!(["鸣", "潮 好"])
        );
    }

    #[tokio::test]
    async fn single_text_keeps_spaces() {
        let mock = start_mock_with(vec![text_meme_info()]).await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 说说 你 好")],
            "表情 说说 你 好",
        );

        let payloads = run_meme_with_args(&test, &plugin, &raw, &domain, "说说 你 好").await;
        assert_eq!(payloads.len(), 1);
        assert!(payloads[0].contains("base64://"), "{}", payloads[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/say")
            .expect("generate request");
        assert_eq!(generate.body.as_ref().unwrap()["texts"], json!(["你 好"]));
    }

    #[tokio::test]
    async fn text_on_image_only_meme_is_ignored() {
        let mock = start_mock().await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let mut test = connected_test();
        test.push_reply(json!({
            "status": "available",
            "base64": STANDARD.encode(sample_png())
        }));
        let (raw, domain) = onebot_domain(
            vec![MessageSegment::text("表情 要图 你好")],
            "表情 要图 你好",
        );

        let images = run_meme_with_args(&test, &plugin, &raw, &domain, "要图 你好").await;
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://"), "{}", images[0]);
        let generate = mock
            .requests()
            .into_iter()
            .find(|request| request.path == "/memes/needimage")
            .expect("generate request");
        assert_eq!(generate.body.as_ref().unwrap()["texts"], json!([]));
    }

    #[test]
    fn bot_mention_is_not_treated_as_an_avatar() {
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::text("表情 要图"),
                MessageSegment::At {
                    user_id: "10000".to_string(),
                },
            ],
            "表情 要图",
        );
        let event = Event::with_domain(&raw, Some(&domain));
        assert!(inputs::mentioned_identities(&event).is_empty());
    }

    #[tokio::test]
    async fn onebot_command_reply_is_active_not_quoted() {
        let mock = start_mock().await;
        let (_host, _plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(vec![MessageSegment::text("标签列表")], "标签列表");
        let event = Event::with_domain(&raw, Some(&domain));
        let data = MatchData::new("标签列表".into()).with_args("".into());
        test.call_command_with(mounted.mounted(), "标签列表", &event, data)
            .await
            .unwrap();

        let action = test
            .actions()
            .into_iter()
            .find(|action| {
                action["action"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("send"))
            })
            .expect("send action");
        assert!(
            action.get("reply_current").is_none(),
            "OneBot 命令回复不应引用触发消息: {action}"
        );
        assert!(action["params"].get("message_id").is_none());
    }

    #[tokio::test]
    async fn qq_official_command_reply_keeps_passive_context() {
        let mock = start_mock().await;
        let (_host, _plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_private(789);
        let raw = json!({
            "platform": "qq_official",
            "post_type": "message",
            "user_id": "789BBEAE7C5853743BEDC07EEFF3B37E",
            "message_type": "private",
            "raw_message": "标签列表",
            "self_id": 102679542,
            "msg_id": "qq-msg-1",
            "event_id": "qq-event-1"
        });
        let event = Event::new(&raw);
        let data = MatchData::new("标签列表".into()).with_args("".into());
        test.call_command_with(mounted.mounted(), "标签列表", &event, data)
            .await
            .unwrap();

        let action = test
            .actions()
            .into_iter()
            .find(|action| {
                action["action"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("send"))
            })
            .expect("send action");
        assert_eq!(action["reply_current"], true);
    }

    #[tokio::test]
    async fn plugin_fallback_dispatches_prefixed_image_tool() {
        let mock = start_mock().await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::Image {
                    source: FileSource::from_wire(format!(
                        "base64://{}",
                        STANDARD.encode(sample_png())
                    )),
                    id: None,
                },
                MessageSegment::text("水平翻转"),
            ],
            "水平翻转",
        );
        let event = Event::with_domain(&raw, Some(&domain));

        let response = handle_prefixed_command(test.bot(), &event, "水平翻转", plugin.state())
            .await
            .unwrap();
        assert!(matches!(response, Some(PluginResponse::Stop)));
        assert_eq!(test.sent_messages().len(), 1);
        assert!(
            mock.requests()
                .iter()
                .any(|request| request.path == "/tools/image_operations/flip_horizontal")
        );
    }

    #[tokio::test]
    async fn failed_image_source_is_skipped_and_next_is_used() {
        let mock = start_mock().await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(vec![MessageSegment::text("表情 要图")], "表情 要图");
        let event = Event::with_domain(&raw, Some(&domain));
        let context = plugin.context();
        let sources = vec![
            format!("{}/missing-image.png", mock.base_url),
            format!("{}/image/result", mock.base_url),
        ];

        let images = inputs::read_images(test.bot(), &event, &context, &sources)
            .await
            .unwrap();
        assert_eq!(images.len(), 1, "404 的图片应被跳过，继续读取下一张");
        assert_eq!(images[0].data, sample_png());
    }

    #[tokio::test]
    async fn reply_image_404_falls_through_to_current_image() {
        let mock = start_mock().await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::Reply {
                    message_id: "2".to_string(),
                    text: None,
                    sender_id: None,
                    images: vec![FileSource::from_wire(format!(
                        "{}/missing-reply.png",
                        mock.base_url
                    ))],
                },
                MessageSegment::Image {
                    source: FileSource::from_wire(format!(
                        "base64://{}",
                        STANDARD.encode(sample_png())
                    )),
                    id: None,
                },
                MessageSegment::text("表情 要图"),
            ],
            "表情 要图",
        );

        let images = run_meme(&test, &plugin, &raw, &domain).await;
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://iVBORw0KGgo"), "{}", images[0]);
        assert!(
            mock.requests()
                .iter()
                .any(|request| request.path == "/memes/needimage")
        );
    }

    #[tokio::test]
    async fn image_operation_command_uses_current_image() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = TestBot::new().in_group(123);
        test.connect_route(RuntimeBotRoute::new("onebot", "test-instance", "10000"));
        let mut raw = group_event(123, 456, "水平翻转");
        raw["platform"] = json!("onebot");
        raw["route"] = json!({
            "platform": "onebot",
            "instance_id": "test-instance",
            "bot_self_id": "10000"
        });
        raw["message"] = json!([
            {"type": "image", "data": {"file": format!("base64://{}", STANDARD.encode(sample_png()))}}
        ]);
        let event = Event::new(&raw);
        let data = MatchData::new("水平翻转".into()).with_args("".into());
        test.call_command_with(mounted.mounted(), "水平翻转", &event, data)
            .await
            .unwrap();

        let images = test.sent_messages();
        assert_eq!(images.len(), 1);
        assert!(
            mock.requests()
                .iter()
                .any(|request| request.path == "/tools/image_operations/flip_horizontal")
        );
    }

    #[tokio::test]
    async fn reply_message_image_is_used() {
        let mock = start_mock().await;
        let (_host, plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::Reply {
                    message_id: "2".to_string(),
                    text: Some("被引用的图片".to_string()),
                    sender_id: None,
                    images: vec![FileSource::from_wire(format!(
                        "base64://{}",
                        STANDARD.encode(sample_png())
                    ))],
                },
                MessageSegment::text("表情 要图"),
            ],
            "表情 要图",
        );

        let images = run_meme(&test, &plugin, &raw, &domain).await;
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://iVBORw0KGgo"), "{}", images[0]);
        // 快照自带图片时不需要额外反查。
        assert!(
            !test
                .actions()
                .iter()
                .any(|action| action["action"] == "get_message")
        );
    }

    #[tokio::test]
    async fn onebot_enriched_reply_snapshot_image_is_used() {
        let mock = start_mock().await;
        let (_host, plugin, _mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (mut raw, domain) = onebot_domain(
            vec![
                MessageSegment::Reply {
                    message_id: "2".to_string(),
                    text: None,
                    sender_id: Some("10000".to_string()),
                    images: Vec::new(),
                },
                MessageSegment::text("表情 要图"),
            ],
            "表情 要图",
        );
        // 宿主在分发前已把被引用消息的图片补进统一消息体。
        raw["message"] = json!([
            {
                "type": "reply",
                "data": {
                    "id": "2",
                    "sender_id": "10000",
                    "images": [format!("base64://{}", STANDARD.encode(sample_png()))]
                }
            },
            {"type": "text", "data": {"text": "表情 要图"}}
        ]);

        let images = run_meme(&test, &plugin, &raw, &domain).await;
        assert_eq!(images.len(), 1);
        assert!(images[0].contains("base64://iVBORw0KGgo"), "{}", images[0]);
        assert!(
            mock.requests()
                .iter()
                .any(|request| request.path == "/memes/needimage")
        );
        assert!(
            !test
                .actions()
                .iter()
                .any(|action| action["action"] == "get_message"),
            "统一消息体已带引用图，不应再反查"
        );
    }

    #[tokio::test]
    async fn image_operation_uses_quoted_snapshot_image() {
        let mock = start_mock().await;
        let (_host, _plugin, mounted) = loaded_plugin(&mock.base_url).await;
        let test = connected_test();
        let (raw, domain) = onebot_domain(
            vec![
                MessageSegment::Reply {
                    message_id: "2".to_string(),
                    text: None,
                    sender_id: Some("10000".to_string()),
                    images: vec![FileSource::from_wire(format!(
                        "base64://{}",
                        STANDARD.encode(sample_png())
                    ))],
                },
                MessageSegment::text("水平翻转"),
            ],
            "水平翻转",
        );
        let event = Event::with_domain(&raw, Some(&domain));
        let data = MatchData::new("水平翻转".into()).with_args("".into());
        test.call_command_with(mounted.mounted(), "水平翻转", &event, data)
            .await
            .unwrap();

        assert_eq!(test.sent_messages().len(), 1);
        assert!(
            mock.requests()
                .iter()
                .any(|request| request.path == "/tools/image_operations/flip_horizontal")
        );
    }
}
