//! 表情参数与快捷指令解析。
//!
//! 普通关键词后面可以跟模板声明的 options，例如 --expression happy；
//! 选项前缀 -/-- 可省略，直接写选项名或别名即可，例如 对称 上、对称 direction top。
//! shortcut 则是一个预先绑定模板、文字和 options 的正则/字面量入口。

use std::collections::HashMap;

use nuono_plugin::serde_json::{Map, Value};
use regex::{Captures, RegexBuilder};

use crate::api::{MemeInfo, MemeOption, MemeShortcut};

#[derive(Debug, Clone)]
pub struct ParsedMemeArgs {
    pub texts: Vec<String>,
    pub options: Value,
}

pub struct ResolvedMeme<'a> {
    pub info: &'a MemeInfo,
    pub texts: Vec<String>,
    pub options: Value,
}

struct ShortcutHit<'a> {
    info: &'a MemeInfo,
    shortcut: &'a MemeShortcut,
    captures: HashMap<String, String>,
    rest: String,
}

struct OptionSpec<'a> {
    option: &'a MemeOption,
    short: Vec<String>,
    long: Vec<String>,
}

/// 先按 shortcut 匹配，再按 key/关键词匹配。
pub fn resolve<'a>(infos: &'a [MemeInfo], raw: &str) -> Result<Option<ResolvedMeme<'a>>, String> {
    if let Some(hit) = find_shortcut(infos, raw) {
        let parsed = parse_for_info(hit.info, &hit.rest)?;
        let preset = if hit.shortcut.args.is_empty() {
            ParsedMemeArgs {
                texts: Vec::new(),
                options: Value::Object(Map::new()),
            }
        } else {
            parse_for_info(hit.info, &hit.shortcut.args.join(" "))?
        };
        let mut texts = hit
            .shortcut
            .texts
            .iter()
            .map(|text| format_template(text, &hit.captures))
            .collect::<Vec<_>>();
        texts.extend(preset.texts);
        texts.extend(parsed.texts);

        let mut options = match hit.shortcut.options.as_object() {
            Some(options) => options.clone(),
            None => Map::new(),
        };
        for (name, value) in options.iter_mut() {
            if let Value::String(value) = value {
                *value = format_template(value, &hit.captures);
            }
            let _ = name;
        }
        if let Some(preset) = preset.options.as_object() {
            for (name, value) in preset {
                options.insert(name.clone(), value.clone());
            }
        }
        if let Some(explicit) = parsed.options.as_object() {
            for (name, value) in explicit {
                options.insert(name.clone(), value.clone());
            }
        }
        return Ok(Some(ResolvedMeme {
            info: hit.info,
            texts,
            options: Value::Object(options),
        }));
    }

    if let Some((info, _, rest)) = find_prefix_name(infos, raw) {
        let parsed = parse_for_info(info, &rest)?;
        return Ok(Some(ResolvedMeme {
            info,
            texts: parsed.texts,
            options: parsed.options,
        }));
    }

    let (query, rest) = split_query(raw);
    let Some(info) = find_meme(infos, query) else {
        return Ok(None);
    };
    let parsed = parse_for_info(info, rest)?;
    Ok(Some(ResolvedMeme {
        info,
        texts: parsed.texts,
        options: parsed.options,
    }))
}

/// 解析指定模板的文字和 options，不处理 shortcut。
pub fn parse_for_info(info: &MemeInfo, raw: &str) -> Result<ParsedMemeArgs, String> {
    let specs = option_specs(info);
    let tokens = raw.split_whitespace().collect::<Vec<_>>();
    let mut texts = Vec::new();
    let mut options = Map::new();
    let mut index = 0;

    while index < tokens.len() {
        let token = tokens[index];
        if token == "--" {
            texts.extend(tokens[index + 1..].iter().map(|value| (*value).to_string()));
            break;
        }

        if let Some((is_long, flag, inline)) = parse_flag(token) {
            let Some(spec) = find_spec(&specs, is_long, flag) else {
                if is_long {
                    return Err(format!("未知选项 --{flag}"));
                }
                texts.push(token.to_string());
                index += 1;
                continue;
            };
            apply_option(spec, inline, &tokens, &mut index, &mut options)?;
        } else if let Some((spec, inline)) = find_bare_spec(&specs, token) {
            apply_option(spec, inline, &tokens, &mut index, &mut options)?;
        } else {
            texts.push(token.to_string());
        }
        index += 1;
    }

    // 空格是分隔符，但只按模板能用的段数切：1 段表情整串保留空格，2 段表情
    // 只在第一个空格切开，剩下的空格留在最后一段；3 段及以上依此类推。
    let limit = info.params.max_texts.max(1);
    let text = texts.join(" ");
    let texts = if text.is_empty() {
        Vec::new()
    } else {
        text.splitn(limit, ' ').map(ToOwned::to_owned).collect()
    };
    Ok(ParsedMemeArgs {
        texts,
        options: Value::Object(options),
    })
}

fn apply_option(
    spec: &OptionSpec<'_>,
    inline: Option<&str>,
    tokens: &[&str],
    index: &mut usize,
    options: &mut Map<String, Value>,
) -> Result<(), String> {
    if spec.option.is_boolean() {
        let value = if let Some(inline) = inline {
            parse_bool(inline).ok_or_else(|| format!("选项 {} 需要布尔值", spec.option.name()))?
        } else {
            !matches!(spec.option.default_value(), Some(Value::Bool(true)))
        };
        options.insert(spec.option.name().to_string(), Value::Bool(value));
    } else {
        let value = if let Some(inline) = inline {
            inline.to_string()
        } else {
            *index += 1;
            tokens
                .get(*index)
                .ok_or_else(|| format!("选项 {} 缺少值", spec.option.name()))?
                .to_string()
        };
        let value = spec.option.parse_value(&value)?;
        options.insert(spec.option.name().to_string(), value);
    }
    Ok(())
}

fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// 不带 -/-- 前缀的选项：精确匹配选项名或 parser_flags 中的别名。
///
/// 也接受 name=value 形式；未知的裸词仍然按文字处理。
fn find_bare_spec<'a, 'b, 't>(
    specs: &'a [OptionSpec<'b>],
    token: &'t str,
) -> Option<(&'a OptionSpec<'b>, Option<&'t str>)> {
    if let Some(spec) = find_bare_name(specs, token) {
        return Some((spec, None));
    }
    let (name, value) = token.split_once('=')?;
    if name.is_empty() {
        return None;
    }
    find_bare_name(specs, name).map(|spec| (spec, Some(value)))
}

fn find_bare_name<'a, 'b>(specs: &'a [OptionSpec<'b>], name: &str) -> Option<&'a OptionSpec<'b>> {
    specs.iter().find(|spec| {
        spec.long
            .iter()
            .chain(spec.short.iter())
            .any(|candidate| candidate == name)
    })
}

fn find_prefix_name<'a>(
    infos: &'a [MemeInfo],
    raw: &str,
) -> Option<(&'a MemeInfo, &'a str, String)> {
    let raw = raw.trim_start();
    let mut best: Option<(&MemeInfo, &str, usize)> = None;
    for info in infos {
        let names =
            std::iter::once(info.key.as_str()).chain(info.keywords.iter().map(String::as_str));
        for name in names {
            if name.is_empty() {
                continue;
            }
            let Some(head) = raw.get(..name.len()) else {
                continue;
            };
            if !head.eq_ignore_ascii_case(name) {
                continue;
            }
            if best
                .as_ref()
                .is_none_or(|(_, _, length)| name.len() > *length)
            {
                best = Some((info, name, name.len()));
            }
        }
    }
    best.map(|(info, name, length)| (info, name, raw[length..].trim_start().to_string()))
}

pub fn find_meme<'a>(infos: &'a [MemeInfo], query: &str) -> Option<&'a MemeInfo> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    infos
        .iter()
        .find(|info| info.key.eq_ignore_ascii_case(query))
        .or_else(|| {
            infos.iter().find(|info| {
                info.keywords
                    .iter()
                    .any(|keyword| keyword.eq_ignore_ascii_case(query))
            })
        })
        .or_else(|| {
            infos.iter().find(|info| {
                info.shortcuts.iter().any(|shortcut| {
                    shortcut.pattern.eq_ignore_ascii_case(query)
                        || shortcut
                            .humanized
                            .as_deref()
                            .is_some_and(|humanized| humanized.eq_ignore_ascii_case(query))
                })
            })
        })
}

fn find_shortcut<'a>(infos: &'a [MemeInfo], raw: &str) -> Option<ShortcutHit<'a>> {
    let mut best: Option<(usize, ShortcutHit<'a>)> = None;
    for info in infos {
        for shortcut in &info.shortcuts {
            if shortcut.pattern.is_empty() {
                continue;
            }
            let boundary_pattern = format!(r"^(?:{})(?:\s+|$)", shortcut.pattern);
            let prefix_pattern = format!(r"^(?:{})", shortcut.pattern);
            let regex = RegexBuilder::new(&boundary_pattern)
                .case_insensitive(true)
                .build()
                .ok()
                .filter(|regex| regex.is_match(raw))
                .or_else(|| {
                    RegexBuilder::new(&prefix_pattern)
                        .case_insensitive(true)
                        .build()
                        .ok()
                });
            let Some(regex) = regex else {
                continue;
            };
            let Some(captures) = regex.captures(raw) else {
                continue;
            };
            let Some(full) = captures.get(0) else {
                continue;
            };
            if full.end() == 0 {
                continue;
            }
            if best
                .as_ref()
                .is_some_and(|(length, _)| *length >= full.end())
            {
                continue;
            }
            let captures = capture_map(&regex, &captures);
            best = Some((
                full.end(),
                ShortcutHit {
                    info,
                    shortcut,
                    captures,
                    rest: raw[full.end()..].trim_start().to_string(),
                },
            ));
        }
    }
    best.map(|(_, hit)| hit)
}

fn capture_map(regex: &regex::Regex, captures: &Captures<'_>) -> HashMap<String, String> {
    regex
        .capture_names()
        .flatten()
        .filter_map(|name| {
            captures
                .name(name)
                .map(|value| (name.to_string(), value.as_str().to_string()))
        })
        .collect()
}

fn option_specs(info: &MemeInfo) -> Vec<OptionSpec<'_>> {
    info.params
        .options
        .iter()
        .map(|option| {
            let flags = option.parser_flags();
            let mut short = flags.short_aliases.clone();
            let mut long = flags.long_aliases.clone();
            if flags.short
                && let Some(first) = option.name().chars().next()
            {
                short.push(first.to_string());
            }
            if flags.long {
                long.push(option.name().to_string());
            }
            if short.is_empty() && long.is_empty() {
                long.push(option.name().to_string());
            }
            short.sort();
            short.dedup();
            long.sort();
            long.dedup();
            OptionSpec {
                option,
                short,
                long,
            }
        })
        .collect()
}

fn find_spec<'a, 'b>(
    specs: &'a [OptionSpec<'b>],
    is_long: bool,
    flag: &str,
) -> Option<&'a OptionSpec<'b>> {
    specs.iter().find(|spec| {
        if is_long {
            spec.long.iter().any(|name| name == flag)
        } else {
            spec.short.iter().any(|name| name == flag)
        }
    })
}

fn parse_flag(token: &str) -> Option<(bool, &str, Option<&str>)> {
    if let Some(rest) = token.strip_prefix("--") {
        if rest.is_empty() {
            return None;
        }
        let (flag, value) = match rest.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (rest, None),
        };
        return Some((true, flag, value));
    }
    let rest = token.strip_prefix('-')?;
    if rest.is_empty() || rest.starts_with('-') {
        return None;
    }
    let (flag, value) = match rest.split_once('=') {
        Some((flag, value)) => (flag, Some(value)),
        None => (rest, None),
    };
    Some((false, flag, value))
}

fn split_query(input: &str) -> (&str, &str) {
    let input = input.trim();
    match input.find(|character: char| character.is_whitespace()) {
        Some(index) => (&input[..index], input[index..].trim_start()),
        None => (input, ""),
    }
}

fn format_template(template: &str, captures: &HashMap<String, String>) -> String {
    let mut output = template.to_string();
    for (name, value) in captures {
        output = output.replace(&format!("{{{name}}}"), value);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuono_plugin::serde_json::json;

    fn info() -> MemeInfo {
        nuono_plugin::serde_json::from_value(json!({
            "key": "test",
            "params": {
                "min_images": 0,
                "max_images": 0,
                "min_texts": 0,
                "max_texts": 3,
                "default_texts": [],
                "options": [
                    {
                        "type": "string",
                        "name": "expression",
                        "default": "normal",
                        "choices": ["normal", "happy"],
                        "parser_flags": {"short": true, "long": true}
                    },
                    {
                        "type": "boolean",
                        "name": "circle",
                        "default": false,
                        "parser_flags": {"long": true}
                    },
                    {
                        "type": "integer",
                        "name": "count",
                        "default": 1,
                        "minimum": 1,
                        "maximum": 9,
                        "parser_flags": {"long": true}
                    },
                    {
                        "type": "float",
                        "name": "ratio",
                        "default": 1.0,
                        "minimum": 0.1,
                        "maximum": 2.0,
                        "parser_flags": {"long": true}
                    }
                ]
            },
            "keywords": ["测试"],
            "shortcuts": [
                {
                    "pattern": "爱丽丝说",
                    "texts": [],
                    "names": [],
                    "options": {"expression": "happy"}
                },
                {
                    "pattern": "低情商[\\s:：]*(?P<low>\\S+)\\s*高情商[\\s:：]*(?P<high>\\S+)",
                    "texts": ["{low}", "{high}"],
                    "options": {}
                }
            ]
        }))
        .unwrap()
    }

    fn symmetric_info() -> MemeInfo {
        nuono_plugin::serde_json::from_value(json!({
            "key": "symmetric",
            "params": {
                "min_images": 1,
                "max_images": 1,
                "min_texts": 0,
                "max_texts": 0,
                "default_texts": [],
                "options": [
                    {
                        "type": "string",
                        "name": "direction",
                        "default": "left",
                        "choices": ["left", "right", "top", "bottom"],
                        "description": "对称方向",
                        "parser_flags": {
                            "short": true,
                            "long": true,
                            "short_aliases": [],
                            "long_aliases": []
                        }
                    },
                    {
                        "type": "boolean",
                        "name": "left",
                        "default": false,
                        "description": "左",
                        "parser_flags": {
                            "short": false,
                            "long": true,
                            "short_aliases": ["左"],
                            "long_aliases": []
                        }
                    },
                    {
                        "type": "boolean",
                        "name": "right",
                        "default": false,
                        "description": "右",
                        "parser_flags": {
                            "short": false,
                            "long": true,
                            "short_aliases": ["右"],
                            "long_aliases": []
                        }
                    },
                    {
                        "type": "boolean",
                        "name": "top",
                        "default": false,
                        "description": "上",
                        "parser_flags": {
                            "short": false,
                            "long": true,
                            "short_aliases": ["上"],
                            "long_aliases": []
                        }
                    },
                    {
                        "type": "boolean",
                        "name": "bottom",
                        "default": false,
                        "description": "下",
                        "parser_flags": {
                            "short": false,
                            "long": true,
                            "short_aliases": ["下"],
                            "long_aliases": []
                        }
                    }
                ]
            },
            "keywords": ["对称"],
            "shortcuts": []
        }))
        .unwrap()
    }

    #[test]
    fn parses_options_and_text() {
        let parsed = parse_for_info(&info(), "--expression happy --circle 你好 世界").unwrap();
        assert_eq!(parsed.texts, vec!["你好", "世界"]);
        assert_eq!(parsed.options["expression"], "happy");
        assert_eq!(parsed.options["circle"], true);

        let parsed = parse_for_info(&info(), "-e normal --circle=false 文本").unwrap();
        assert_eq!(parsed.options["expression"], "normal");
        assert_eq!(parsed.options["circle"], false);
        assert_eq!(parsed.texts, vec!["文本"]);
    }

    #[test]
    fn parses_bare_options_without_prefix() {
        let parsed = parse_for_info(&info(), "expression happy circle 你好 世界").unwrap();
        assert_eq!(parsed.texts, vec!["你好", "世界"]);
        assert_eq!(parsed.options["expression"], "happy");
        assert_eq!(parsed.options["circle"], true);

        let parsed = parse_for_info(&info(), "e normal 文本").unwrap();
        assert_eq!(parsed.options["expression"], "normal");
        assert_eq!(parsed.texts, vec!["文本"]);

        let parsed = parse_for_info(&info(), "expression=happy circle=false").unwrap();
        assert_eq!(parsed.options["expression"], "happy");
        assert_eq!(parsed.options["circle"], false);
        assert!(parsed.texts.is_empty());

        let parsed = parse_for_info(&info(), "count 3 ratio 0.5 文本").unwrap();
        assert_eq!(parsed.options["count"], 3);
        assert_eq!(parsed.options["ratio"], 0.5);
        assert_eq!(parsed.texts, vec!["文本"]);

        let parsed = parse_for_info(&info(), "上句 未知=值").unwrap();
        assert_eq!(parsed.texts, vec!["上句", "未知=值"]);
        assert!(parsed.options.as_object().unwrap().is_empty());

        let parsed = parse_for_info(&info(), "-- expression circle").unwrap();
        assert_eq!(parsed.texts, vec!["expression", "circle"]);
        assert!(parsed.options.as_object().unwrap().is_empty());
    }

    #[test]
    fn splits_texts_by_template_slots() {
        let parsed = parse_for_info(&info(), "鸣 潮").unwrap();
        assert_eq!(parsed.texts, vec!["鸣", "潮"]);

        // info 的 max_texts 是 3：切两刀，后面的空格留在最后一段。
        let parsed = parse_for_info(&info(), "甲 乙 丙 丁 戊").unwrap();
        assert_eq!(parsed.texts, vec!["甲", "乙", "丙 丁 戊"]);

        // | 不再有分隔语义，会原样作为文字保留。
        let parsed = parse_for_info(&info(), "鸣|潮").unwrap();
        assert_eq!(parsed.texts, vec!["鸣|潮"]);
    }

    #[test]
    fn rejects_bad_option_values() {
        assert!(parse_for_info(&info(), "--expression angry").is_err());
        assert!(parse_for_info(&info(), "--expression").is_err());
        assert!(parse_for_info(&info(), "expression angry").is_err());
        assert!(parse_for_info(&info(), "expression").is_err());
        assert!(parse_for_info(&info(), "count 0").is_err());
        assert!(parse_for_info(&info(), "ratio 3").is_err());
        assert!(parse_for_info(&info(), "--missing value").is_err());
    }

    #[test]
    fn matches_symmetric_options_with_and_without_prefix() {
        let infos = vec![symmetric_info()];
        for (alias, name) in [
            ("左", "left"),
            ("右", "right"),
            ("上", "top"),
            ("下", "bottom"),
        ] {
            for raw in [
                format!("对称 -{alias}"),
                format!("对称 {alias}"),
                format!("对称 {name}"),
                format!("对称{name}"),
            ] {
                let resolved = resolve(&infos, &raw).unwrap().unwrap();
                assert_eq!(resolved.info.key, "symmetric");
                assert_eq!(resolved.options[name], true, "{raw}");
                assert!(resolved.texts.is_empty(), "{raw}");
            }
        }

        let resolved = resolve(&infos, "对称 direction top").unwrap().unwrap();
        assert_eq!(resolved.options["direction"], "top");
        assert!(resolved.texts.is_empty());

        let resolved = resolve(&infos, "对称 direction=bottom").unwrap().unwrap();
        assert_eq!(resolved.options["direction"], "bottom");

        assert!(resolve(&infos, "对称 direction middle").is_err());
        assert!(resolve(&infos, "对称 direction").is_err());

        let resolved = resolve(&infos, "对称 -- direction").unwrap().unwrap();
        assert_eq!(resolved.texts, vec!["direction"]);
        assert!(resolved.options.as_object().unwrap().is_empty());
    }

    #[test]
    fn matches_literal_and_regex_shortcuts() {
        let infos = vec![info()];
        let resolved = resolve(&infos, "爱丽丝说 你好").unwrap().unwrap();
        assert_eq!(resolved.info.key, "test");
        assert_eq!(resolved.texts, vec!["你好"]);
        assert_eq!(resolved.options["expression"], "happy");

        let resolved = resolve(&infos, "低情商 我饿了 高情商 我也饿了")
            .unwrap()
            .unwrap();
        assert_eq!(resolved.texts, vec!["我饿了", "我也饿了"]);
    }

    #[test]
    fn matches_shortcut_and_keyword_without_space() {
        let infos = vec![info()];
        let resolved = resolve(&infos, "爱丽丝说你好").unwrap().unwrap();
        assert_eq!(resolved.texts, vec!["你好"]);
        assert_eq!(resolved.options["expression"], "happy");

        let resolved = resolve(&infos, "测试你好").unwrap().unwrap();
        assert_eq!(resolved.texts, vec!["你好"]);
    }

    #[test]
    fn applies_python_shortcut_args() {
        let mut item = info();
        item.shortcuts.push(MemeShortcut {
            pattern: "开心".into(),
            humanized: Some("开心".into()),
            texts: Vec::new(),
            options: Value::Null,
            args: vec!["--expression".into(), "happy".into()],
        });
        let infos = vec![item];
        let resolved = resolve(&infos, "开心 你好").unwrap().unwrap();
        assert_eq!(resolved.texts, vec!["你好"]);
        assert_eq!(resolved.options["expression"], "happy");
    }

    #[test]
    fn keyword_lookup_still_works() {
        let infos = vec![info()];
        let resolved = resolve(&infos, "测试 一段 二段").unwrap().unwrap();
        assert_eq!(resolved.texts, vec!["一段", "二段"]);
        assert!(resolved.options.as_object().unwrap().is_empty());
    }
}
