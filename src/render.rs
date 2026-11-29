//! 轻量图片渲染：帮助图与全部表情总览图。
//!
//! 使用内置 Source Han Sans CN VF，保证中英文关键词在 Windows/Linux/macOS
//! 都能显示；布局尽量接近 MemeApp 的 editorial 风格，但只依赖 image + ab_glyph。

use std::sync::OnceLock;

use ab_glyph::{Font, FontArc, Glyph, PxScale, ScaleFont, point};
use anyhow::{Result, anyhow};
use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder, Rgba, RgbaImage};

const FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/NotoSansCJKsc-Regular.otf");
const WIDTH: u32 = 1200;
const PAD: i32 = 64;
const BG: [u8; 4] = [247, 247, 245, 255];
const TEXT: [u8; 4] = [25, 27, 30, 255];
const MUTED: [u8; 4] = [91, 96, 104, 255];
const DIMMED: [u8; 4] = [137, 141, 148, 255];
const GOLD: [u8; 4] = [176, 124, 37, 255];
const SAGE: [u8; 4] = [73, 137, 91, 255];
const MAUVE: [u8; 4] = [126, 87, 151, 255];
const HAIRLINE: [u8; 4] = [205, 207, 210, 255];
const HAIRLINE_SOFT: [u8; 4] = [226, 227, 229, 255];

static FONT: OnceLock<Option<FontArc>> = OnceLock::new();

fn font() -> Result<&'static FontArc> {
    FONT.get_or_init(|| FontArc::try_from_slice(FONT_BYTES).ok())
        .as_ref()
        .ok_or_else(|| anyhow!("内置 Noto Sans CJK 字体解析失败"))
}

fn scale(size: f32) -> PxScale {
    PxScale::from(size)
}

fn text_width(text: &str, size: f32) -> i32 {
    let Ok(font) = font() else {
        return 0;
    };
    let scaled = font.as_scaled(scale(size));
    text.chars()
        .map(|character| scaled.h_advance(font.glyph_id(character)))
        .sum::<f32>()
        .ceil() as i32
}

fn line_height(size: f32) -> i32 {
    (size * 1.45).ceil() as i32
}

fn wrap_text(text: &str, size: f32, max_width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut width = 0.0f32;
    let Ok(font) = font() else {
        return vec![text.to_string()];
    };
    let scaled = font.as_scaled(scale(size));
    for character in text.chars() {
        if character == '\n' {
            lines.push(std::mem::take(&mut current));
            width = 0.0;
            continue;
        }
        let advance = scaled.h_advance(font.glyph_id(character));
        if width + advance > max_width as f32 && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            width = 0.0;
        }
        current.push(character);
        width += advance;
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn blend(image: &mut RgbaImage, x: i32, y: i32, color: [u8; 4], coverage: f32) {
    if x < 0 || y < 0 || x >= image.width() as i32 || y >= image.height() as i32 {
        return;
    }
    let coverage = coverage.clamp(0.0, 1.0);
    let pixel = image.get_pixel_mut(x as u32, y as u32);
    for index in 0..3 {
        let background = pixel.0[index] as f32;
        pixel.0[index] =
            (color[index] as f32 * coverage + background * (1.0 - coverage)).round() as u8;
    }
    pixel.0[3] = 255;
}

fn fill_rect(image: &mut RgbaImage, x: i32, y: i32, width: i32, height: i32, color: [u8; 4]) {
    for py in y.max(0)..(y + height).min(image.height() as i32) {
        for px in x.max(0)..(x + width).min(image.width() as i32) {
            image.put_pixel(px as u32, py as u32, Rgba(color));
        }
    }
}

fn hairline(image: &mut RgbaImage, x: i32, y: i32, width: i32, color: [u8; 4]) {
    fill_rect(image, x, y, width, 1, color);
}

fn draw_text(image: &mut RgbaImage, x: i32, y: i32, text: &str, size: f32, color: [u8; 4]) {
    let Ok(font) = font() else {
        return;
    };
    let scaled = font.as_scaled(scale(size));
    let baseline = y as f32 + scaled.ascent();
    let mut pen_x = x as f32;
    for character in text.chars() {
        let glyph_id = font.glyph_id(character);
        if character == ' ' {
            pen_x += scaled.h_advance(glyph_id);
            continue;
        }
        let glyph = Glyph {
            id: glyph_id,
            scale: scale(size),
            position: point(pen_x, baseline),
        };
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                blend(
                    image,
                    bounds.min.x as i32 + gx as i32,
                    bounds.min.y as i32 + gy as i32,
                    color,
                    coverage,
                );
            });
        }
        pen_x += scaled.h_advance(glyph_id);
    }
}

/// 生成一张白色空白 PNG，用于表情详情示意图。
pub(crate) fn render_ascii_art(data: &[u8]) -> anyhow::Result<String> {
    let image =
        image::load_from_memory(data).map_err(|error| anyhow::anyhow!("解析图片失败：{error}"))?;
    let (width, height) = (image.width(), image.height());
    let target_width = width.clamp(1, 64);
    let target_height = ((height as f64 / width.max(1) as f64) * target_width as f64 * 0.5)
        .round()
        .clamp(1.0, 40.0) as u32;
    let gray = image.to_luma8();
    let resized = image::imageops::resize(
        &gray,
        target_width,
        target_height,
        image::imageops::FilterType::Triangle,
    );
    let ramp = ['@', '%', '#', '*', '+', '=', '-', ':', '.', ' '];
    let mut output = String::with_capacity((target_width + 1) as usize * target_height as usize);
    for y in 0..target_height {
        for x in 0..target_width {
            let value = resized.get_pixel(x, y).0[0] as usize;
            let index = value * (ramp.len() - 1) / 255;
            output.push(ramp[index]);
        }
        output.push('\n');
    }
    Ok(output.trim_end().to_string())
}

pub fn blank_png(width: u32, height: u32) -> Result<Vec<u8>> {
    encode(RgbaImage::from_pixel(
        width.max(1),
        height.max(1),
        Rgba([255, 255, 255, 255]),
    ))
}

fn encode(image: RgbaImage) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        ColorType::Rgba8.into(),
    )?;
    Ok(bytes)
}

fn sections() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    vec![
        (
            "查看 / 浏览",
            vec![
                ("表情列表", "绘制全部表情总览图，完整显示可用和标签禁用"),
                ("表情帮助 / 插件帮助", "绘制本帮助图"),
                (
                    "表情详情 <名称>",
                    "查看参数、快捷指令，并附空白图生成的示意图",
                ),
                ("表情搜索 <关键词>", "按关键词或标签搜索"),
                ("标签列表", "绘制标签总览图，按可用数量排序"),
            ],
        ),
        (
            "制作表情",
            vec![
                (
                    "<前缀><关键词或快捷指令> [选项] [文字]",
                    "前缀默认空；关键词和文字之间不强制空格",
                ),
                ("随机表情 [文字]", "从数量匹配且未被标签禁用的表情中随机"),
                ("示例", "爱丽丝说 你好 / 测试你好 / 摸 自己"),
            ],
        ),
        (
            "选项与快捷指令",
            vec![
                ("--option value", "长选项；也支持 --option=value"),
                ("-o value", "短选项，具体以模板 parser_flags 为准"),
                ("--flag / --flag=false", "布尔选项"),
                ("快捷指令", "模板预置的正则/别名，可继续带文字和选项"),
            ],
        ),
        (
            "标签管理（bot_admin）",
            vec![
                (
                    "禁用标签 <标签1,标签2>",
                    "按标签禁用一批表情，制作/列表/搜索/随机全部生效",
                ),
                ("启用标签 <标签1,标签2>", "恢复被标签禁用的表情"),
                ("标签列表", "绘制标签总览图，按可用数量排序"),
                ("禁用表情 <名称>", "单独禁用某一个表情"),
                ("启用表情 <名称>", "恢复被单独禁用的表情"),
            ],
        ),
        (
            "图片工具（字符化不依赖后端）",
            vec![
                ("图片操作", "查看翻转、缩放、裁剪、拼接和 GIF 命令"),
                ("水平翻转 / 竖直翻转 / 旋转", "基础变换"),
                ("缩放 / 裁剪 / 灰度 / 黑白 / 反相", "尺寸和颜色处理"),
                ("字符化 / 字符画", "把图片转成字符画文本"),
                ("gif分解 / gif合成 / gif倒放 / gif变速", "GIF 编辑"),
            ],
        ),
        (
            "服务与配置",
            vec![
                ("api_type = auto / py / rs", "自动探测 Python 或 Rust 后端"),
                ("auto_install = true", "本机 Rust 服务不可用时自动下载启动"),
                ("auto_avatar = true", "图片不足时用发送者头像补位"),
                ("command_prefix", "制作表情前缀，默认为空"),
                ("enable_text_memes", "是否启用纯文字表情"),
                ("enable_image_memes", "是否启用纯图片表情"),
                ("enable_mixed_memes", "是否启用图文混合表情"),
            ],
        ),
    ]
}

/// 渲染插件帮助图。
pub fn render_help_png(prefix: &str) -> Result<Vec<u8>> {
    let prefix = prefix.trim();
    let prefix_label = if prefix.is_empty() {
        "（空）".to_string()
    } else {
        prefix.to_string()
    };
    let sections = sections();
    let left = 120;
    let content_width = 960;
    let command_width = 410;
    let description_x = left + command_width + 30;
    let description_width = content_width - command_width - 30;
    let mut height = left + 34 + line_height(56.0) + 16 + line_height(22.0) + 22;
    for (_, items) in &sections {
        height += line_height(28.0) + 12;
        for (command, description) in items {
            let command_lines = wrap_text(command, 20.0, command_width).len().min(2) as i32;
            let description_lines =
                wrap_text(description, 17.0, description_width).len().min(3) as i32;
            height +=
                (command_lines * line_height(20.0)).max(description_lines * line_height(17.0)) + 14;
        }
        height += 22;
    }
    height += left + 52;
    height = height.max(640);

    let mut image = RgbaImage::from_pixel(WIDTH, height as u32, Rgba(BG));
    let mut y = left;
    draw_text(&mut image, left, y, "MEMES API", 15.0, GOLD);
    y += 30;
    draw_text(&mut image, left, y, "表情包帮助", 54.0, TEXT);
    y += line_height(56.0) + 6;
    draw_text(
        &mut image,
        left,
        y,
        &format!("前缀  {prefix_label}    ·    Python / Rust 双后端"),
        22.0,
        MUTED,
    );
    y += line_height(22.0) + 18;
    hairline(&mut image, left, y, content_width, HAIRLINE);
    y += 22;

    for (index, (title, items)) in sections.iter().enumerate() {
        draw_text(
            &mut image,
            left,
            y,
            &format!("{:02}  {title}", index + 1),
            28.0,
            TEXT,
        );
        y += line_height(28.0) + 8;
        hairline(&mut image, left, y, content_width, HAIRLINE_SOFT);
        y += 16;
        for (command, description) in items {
            let command_lines = wrap_text(command, 20.0, command_width);
            let mut command_y = y;
            for line in command_lines.iter().take(2) {
                draw_text(&mut image, left, command_y, line, 20.0, TEXT);
                command_y += line_height(20.0);
            }
            let description_lines = wrap_text(description, 17.0, description_width);
            let mut description_y = y;
            for line in description_lines.iter().take(3) {
                draw_text(&mut image, description_x, description_y, line, 17.0, MUTED);
                description_y += line_height(17.0);
            }
            y = command_y.max(description_y).max(y + line_height(20.0)) + 12;
        }
        y += 18;
    }
    let footer_y = y + 8;
    hairline(&mut image, left, footer_y, content_width, HAIRLINE);
    draw_text(
        &mut image,
        left,
        footer_y + 20,
        "表情列表看全部表情 · 标签列表看标签 · 图片操作看图片工具",
        15.0,
        DIMMED,
    );
    let final_height = (footer_y + 20 + line_height(15.0) + left).max(640) as u32;
    let cropped =
        image::imageops::crop_imm(&image, 0, 0, WIDTH, final_height.min(image.height())).to_image();
    encode(cropped)
}

#[derive(Debug, Clone)]
pub struct TagListItem {
    pub label: String,
    pub count: usize,
    pub disabled: bool,
}

/// 渲染标签总览图；可用和禁用分段，段内按数量从多到少。
pub fn render_tag_list_png(items: &[TagListItem]) -> Result<Vec<u8>> {
    let available = items.iter().filter(|item| !item.disabled).count();
    let disabled = items.len() - available;
    let columns = if items.len() <= 30 {
        3
    } else if items.len() <= 120 {
        4
    } else {
        5
    };
    let content_width = WIDTH as i32 - PAD * 2;
    let gap = 14;
    let cell_width = (content_width - gap * (columns as i32 - 1)) / columns as i32;
    let row_height = 54;
    let header_height = PAD + 34 + line_height(54.0) + 16 + line_height(22.0) + 28;
    let section_height = line_height(28.0) + 22;
    let available_rows = available.div_ceil(columns);
    let disabled_rows = disabled.div_ceil(columns);
    let mut height = header_height
        + section_height
        + available_rows.max(1) as i32 * row_height
        + 30
        + if disabled > 0 {
            section_height + disabled_rows as i32 * row_height + 30
        } else {
            0
        }
        + 76;
    height = height.max(640);
    let mut image = RgbaImage::from_pixel(WIDTH, height as u32, Rgba(BG));
    let mut y = PAD;
    draw_text(&mut image, PAD, y, "TAGS INDEX", 15.0, GOLD);
    y += 30;
    draw_text(&mut image, PAD, y, "标签总览", 54.0, TEXT);
    y += line_height(56.0) + 6;
    draw_text(
        &mut image,
        PAD,
        y,
        &format!(
            "共 {} 个标签  ·  可用 {available}  ·  禁用 {disabled}",
            items.len()
        ),
        22.0,
        MUTED,
    );
    y += line_height(22.0) + 20;
    hairline(&mut image, PAD, y, content_width, HAIRLINE);
    y += 22;

    let mut available_items = items
        .iter()
        .filter(|item| !item.disabled)
        .collect::<Vec<_>>();
    available_items.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.label.cmp(&right.label))
    });
    let mut disabled_items = items
        .iter()
        .filter(|item| item.disabled)
        .collect::<Vec<_>>();
    disabled_items.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.label.cmp(&right.label))
    });

    y = draw_tag_section(
        &mut image,
        y,
        "可用标签",
        SAGE,
        available,
        &available_items,
        columns,
        cell_width,
        row_height,
    );
    if !disabled_items.is_empty() {
        y = draw_tag_section(
            &mut image,
            y,
            "禁用标签",
            MAUVE,
            disabled,
            &disabled_items,
            columns,
            cell_width,
            row_height,
        );
    }
    let _ = y;
    let footer_y = height - 58;
    hairline(&mut image, PAD, footer_y, content_width, HAIRLINE);
    draw_text(
        &mut image,
        PAD,
        footer_y + 20,
        "禁用标签 / 启用标签 管理标签 · 禁用表情 / 启用表情 管理单个表情",
        15.0,
        DIMMED,
    );
    encode(image)
}

#[allow(clippy::too_many_arguments)]
fn draw_tag_section(
    image: &mut RgbaImage,
    mut y: i32,
    title: &str,
    accent: [u8; 4],
    count: usize,
    section_items: &[&TagListItem],
    columns: usize,
    cell_width: i32,
    row_height: i32,
) -> i32 {
    fill_rect(image, PAD, y + 8, 8, 8, accent);
    draw_text(image, PAD + 18, y, &format!("{title}  {count}"), 28.0, TEXT);
    y += line_height(28.0) + 10;
    hairline(image, PAD, y, WIDTH as i32 - PAD * 2, HAIRLINE_SOFT);
    y += 14;
    if section_items.is_empty() {
        draw_text(image, PAD + 4, y + 4, "（无）", 20.0, DIMMED);
        return y + row_height;
    }
    let number_font = 15.0;
    for (index, item) in section_items.iter().enumerate() {
        let column = index % columns;
        let row = index / columns;
        let x = PAD + column as i32 * (cell_width + 14);
        let cell_y = y + row as i32 * row_height;
        fill_rect(image, x, cell_y + 10, 5, 5, accent);
        let label = item.label.clone();
        let size = fit_size(&label, 18.0, cell_width - 70, 14.0);
        draw_text(image, x + 14, cell_y + 4, &label, size, TEXT);
        let count_label = format!("{} 个", item.count);
        draw_text(
            image,
            x + cell_width - text_width(&count_label, number_font) - 4,
            cell_y + 4,
            &count_label,
            number_font,
            DIMMED,
        );
        hairline(image, x, cell_y + row_height - 2, cell_width, HAIRLINE_SOFT);
    }
    y + (section_items.len().div_ceil(columns) as i32) * row_height + 18
}

#[derive(Debug, Clone)]
pub struct MemeListItem {
    pub label: String,
    pub key: String,
    pub disabled: bool,
    pub reason: String,
}

fn columns(total: usize) -> usize {
    match total {
        0..=60 => 3,
        61..=240 => 4,
        241..=600 => 5,
        _ => 6,
    }
}

/// 渲染全部表情总览图，不截断条目。
pub fn render_meme_list_png(items: &[MemeListItem], backend: &str) -> Result<Vec<u8>> {
    let available = items.iter().filter(|item| !item.disabled).count();
    let disabled = items.len() - available;
    let columns = columns(items.len());
    let content_width = WIDTH as i32 - PAD * 2;
    let gap = 14;
    let cell_width = (content_width - gap * (columns as i32 - 1)) / columns as i32;
    let row_height = 62;
    let header_height = PAD + 34 + line_height(56.0) + 16 + line_height(22.0) + 28;
    let section_height = line_height(28.0) + 22;
    let available_rows = available.div_ceil(columns);
    let disabled_rows = disabled.div_ceil(columns);
    let mut height = header_height
        + section_height
        + available_rows.max(1) as i32 * row_height
        + 30
        + if disabled > 0 {
            section_height + disabled_rows as i32 * row_height + 30
        } else {
            0
        }
        + 76;
    height = height.max(640);

    let mut image = RgbaImage::from_pixel(WIDTH, height as u32, Rgba(BG));
    let mut y = PAD;
    draw_text(&mut image, PAD, y, "MEMES INDEX", 15.0, GOLD);
    y += 30;
    draw_text(&mut image, PAD, y, "表情总览", 54.0, TEXT);
    y += line_height(56.0) + 6;
    draw_text(
        &mut image,
        PAD,
        y,
        &format!(
            "共 {} 个  ·  {backend} 后端  ·  可用 {available}  ·  禁用 {disabled}",
            items.len()
        ),
        22.0,
        MUTED,
    );
    y += line_height(22.0) + 20;
    draw_legend(&mut image, WIDTH as i32 - PAD, PAD + 8);
    hairline(&mut image, PAD, y, content_width, HAIRLINE);
    y += 22;

    let all_items = items.iter().collect::<Vec<_>>();
    let available_items = all_items
        .iter()
        .filter(|item| !item.disabled)
        .copied()
        .collect::<Vec<_>>();
    let disabled_items = all_items
        .iter()
        .filter(|item| item.disabled)
        .copied()
        .collect::<Vec<_>>();

    y = draw_section(
        &mut image,
        y,
        "可用",
        SAGE,
        available,
        &available_items,
        columns,
        cell_width,
        row_height,
        items,
    );
    if !disabled_items.is_empty() {
        y = draw_section(
            &mut image,
            y,
            "禁用",
            MAUVE,
            disabled,
            &disabled_items,
            columns,
            cell_width,
            row_height,
            items,
        );
    }
    let _ = y;
    hairline(&mut image, PAD, height - 58, content_width, HAIRLINE);
    draw_text(
        &mut image,
        PAD,
        height - 38,
        "发送  表情详情 <名称>  查看单个参数 · 标签列表 查看标签",
        15.0,
        DIMMED,
    );
    encode(image)
}

#[allow(clippy::too_many_arguments)]
fn draw_section(
    image: &mut RgbaImage,
    mut y: i32,
    title: &str,
    accent: [u8; 4],
    count: usize,
    section_items: &[&MemeListItem],
    columns: usize,
    cell_width: i32,
    row_height: i32,
    all_items: &[MemeListItem],
) -> i32 {
    fill_rect(image, PAD, y + 8, 8, 8, accent);
    draw_text(image, PAD + 18, y, &format!("{title}  {count}"), 28.0, TEXT);
    y += line_height(28.0) + 10;
    hairline(image, PAD, y, WIDTH as i32 - PAD * 2, HAIRLINE_SOFT);
    y += 14;
    if section_items.is_empty() {
        draw_text(image, PAD + 4, y + 4, "（无）", 20.0, DIMMED);
        return y + row_height;
    }
    let number_width = text_width("0000", 14.0) + 10;
    for (index, item) in section_items.iter().enumerate() {
        let column = index % columns;
        let row = index / columns;
        let x = PAD + column as i32 * (cell_width + 14);
        let cell_y = y + row as i32 * row_height;
        let number = all_items
            .iter()
            .position(|candidate| candidate.key == item.key)
            .unwrap_or(index)
            + 1;
        draw_text(image, x, cell_y + 6, &format!("{number:>4}"), 14.0, GOLD);
        let label = if item.reason.is_empty() {
            format!("{}（{}）", item.label, item.key)
        } else {
            format!("{}（{}）", item.label, item.reason)
        };
        let label_x = x + number_width;
        let label_width = cell_width - number_width;
        let label_size = fit_size(&label, 18.0, label_width, 14.0);
        let lines = wrap_text(&label, label_size, label_width);
        let max_lines = if lines.len() > 1 { 2 } else { 1 };
        let mut label_y = cell_y + 5;
        for line in lines.iter().take(max_lines) {
            draw_text(image, label_x, label_y, line, label_size, TEXT);
            label_y += line_height(label_size);
        }
        hairline(image, x, cell_y + row_height - 2, cell_width, HAIRLINE_SOFT);
    }
    y + (section_items.len().div_ceil(columns) as i32) * row_height + 18
}

fn fit_size(text: &str, mut size: f32, max_width: i32, minimum: f32) -> f32 {
    while size > minimum && text_width(text, size) > max_width {
        size -= 0.5;
    }
    size
}

fn draw_legend(image: &mut RgbaImage, right: i32, y: i32) {
    let entries = [(SAGE, "可用"), (MAUVE, "禁用")];
    let size = 15.0;
    let gap = 18;
    let mut width = 0;
    for (_, label) in entries {
        width += text_width(label, size) + 18 + gap;
    }
    let mut x = right - width + gap;
    for (color, label) in entries {
        fill_rect(image, x, y + 6, 8, 8, color);
        draw_text(image, x + 14, y, label, size, MUTED);
        x += text_width(label, size) + 18 + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "生成视觉预览"]
    fn writes_previews() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        std::fs::write(
            root.join("../../target/help-preview.png"),
            render_help_png("").unwrap(),
        )
        .unwrap();
        let items = (0..80)
            .map(|index| MemeListItem {
                label: format!("示例表情{index}"),
                key: format!("meme_{index}"),
                disabled: index % 9 == 0,
                reason: if index % 9 == 0 {
                    "标签：测试".to_string()
                } else {
                    String::new()
                },
            })
            .collect::<Vec<_>>();
        std::fs::write(
            root.join("../../target/list-preview.png"),
            render_meme_list_png(&items, "Rust").unwrap(),
        )
        .unwrap();
        let tags = (0..30)
            .map(|index| TagListItem {
                label: format!("标签{index}"),
                count: 80 - index,
                disabled: index % 4 == 0,
            })
            .collect::<Vec<_>>();
        std::fs::write(
            root.join("../../target/tag-preview.png"),
            render_tag_list_png(&tags).unwrap(),
        )
        .unwrap();
    }

    #[test]
    #[ignore = "压力测试：生成 1000 个表情和 300 个标签"]
    fn stress_render_large_catalogs() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let items = (0..1000)
            .map(|index| MemeListItem {
                label: format!("压力表情{index}"),
                key: format!("stress_{index}"),
                disabled: index % 11 == 0,
                reason: if index % 11 == 0 {
                    "标签：压力测试".to_string()
                } else {
                    String::new()
                },
            })
            .collect::<Vec<_>>();
        let started = std::time::Instant::now();
        let list = render_meme_list_png(&items, "Rust").unwrap();
        let list_ms = started.elapsed().as_millis();
        let image = image::load_from_memory(&list).unwrap();
        std::fs::write(root.join("../../target/stress-list.png"), &list).unwrap();

        let tags = (0..300)
            .map(|index| TagListItem {
                label: format!("压力标签{index}"),
                count: 1000 - index,
                disabled: index % 5 == 0,
            })
            .collect::<Vec<_>>();
        let started = std::time::Instant::now();
        let tag_png = render_tag_list_png(&tags).unwrap();
        let tag_ms = started.elapsed().as_millis();
        let tag_image = image::load_from_memory(&tag_png).unwrap();
        std::fs::write(root.join("../../target/stress-tags.png"), &tag_png).unwrap();

        println!(
            "stress list: {}x{} {}KB {}ms; tags: {}x{} {}KB {}ms",
            image.width(),
            image.height(),
            list.len() / 1024,
            list_ms,
            tag_image.width(),
            tag_image.height(),
            tag_png.len() / 1024,
            tag_ms
        );
    }

    #[test]
    fn renders_ascii_art() {
        let image = RgbaImage::from_pixel(8, 8, image::Rgba([32, 32, 32, 255]));
        let png = encode(image).unwrap();
        let art = render_ascii_art(&png).unwrap();
        assert!(!art.trim().is_empty());
        assert!(art.lines().count() <= 40);
        assert!(
            art.chars()
                .all(|ch| ch == '\n' || ch == ' ' || ch.is_ascii())
        );
    }

    #[test]
    fn renders_help_and_all_memes() {
        let help = render_help_png("").unwrap();
        assert!(help.starts_with(b"\x89PNG"));
        let help = image::load_from_memory(&help).unwrap();
        assert!(help.width() >= 1000);

        let items = (0..40)
            .map(|index| MemeListItem {
                label: format!("表情{index}"),
                key: format!("meme_{index}"),
                disabled: index % 7 == 0,
                reason: if index % 7 == 0 {
                    "标签：测试".to_string()
                } else {
                    String::new()
                },
            })
            .collect::<Vec<_>>();
        let list = render_meme_list_png(&items, "Rust").unwrap();
        assert!(list.starts_with(b"\x89PNG"));
        let list = image::load_from_memory(&list).unwrap();
        assert!(list.height() > 1000);

        let tags = (0..30)
            .map(|index| TagListItem {
                label: format!("标签{index}"),
                count: index,
                disabled: index % 4 == 0,
            })
            .collect::<Vec<_>>();
        let tags = render_tag_list_png(&tags).unwrap();
        assert!(tags.starts_with(b"\x89PNG"));
        let tags = image::load_from_memory(&tags).unwrap();
        assert!(tags.height() > 500);
    }
}
