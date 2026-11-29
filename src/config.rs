//! 插件配置声明。默认值与表单由 Nuono 根据这里的字段生成。

use std::time::Duration;

use nuono_plugin::{ConfigSchema, serde::Deserialize};

#[derive(Debug, Clone, Deserialize, ConfigSchema)]
#[serde(crate = "nuono_plugin::serde")]
pub struct Config {
    /// meme-generator 服务地址；Python 版和 Rust 版都使用这个地址
    #[config(default = "http://127.0.0.1:2233")]
    pub api_url: String,

    /// 后端类型：auto=自动探测，py=Python 版 meme-generator，rs=Rust 版
    #[config(default = "auto")]
    pub api_type: String,

    /// 单次 API 请求超时（秒），生成图片通常比普通查询慢
    #[config(default = 60, min = 5, max = 180)]
    pub timeout_secs: i64,

    /// 本机服务不可达时，自动下载并启动官方 meme-generator release
    #[config(default = true)]
    pub auto_install: bool,

    /// 图片不足模板要求时，自动用发送者头像补位
    #[config(default = true)]
    pub auto_avatar: bool,

    /// 制作表情时的指令前缀；留空表示直接发送关键词或快捷指令
    #[config(default = "")]
    pub command_prefix: String,

    /// 是否读取用户消息体里的图片
    #[config(default = true)]
    pub allow_message_images: bool,

    /// 是否读取引用/回复消息里的图片
    #[config(default = true)]
    pub allow_reply_images: bool,

    /// 是否启用纯文字表情（模板不接收图片）
    #[config(default = true)]
    pub enable_text_memes: bool,

    /// 是否启用纯图片表情（模板不接收文字）
    #[config(default = true)]
    pub enable_image_memes: bool,

    /// 是否启用图文混合表情（模板同时支持图片和文字）
    #[config(default = true)]
    pub enable_mixed_memes: bool,

    /// 输入文字黑名单，多个词用逗号/空格分隔；命中后拒绝绘制
    #[config(default = "傻逼")]
    pub blocked_words: String,
}

impl Config {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.clamp(5, 180) as u64)
    }

    pub fn backend_type(&self) -> &str {
        match self.api_type.trim().to_ascii_lowercase().as_str() {
            "py" | "python" => "py",
            "rs" | "rust" => "rs",
            _ => "auto",
        }
    }
}
