//! meme-generator-rs HTTP API 客户端。
//!
//! 只封装插件用到的最小接口：列表、版本、搜索、图片上传、生成和结果下载。
//! 所有请求都复用宿主注入的 HTTP 客户端策略，并额外设置适合生成图片的超时。

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nuono_plugin::PluginHttpClient;
use nuono_plugin::serde::de::DeserializeOwned;
use nuono_plugin::serde::{Deserialize, Serialize};
use nuono_plugin::serde_json::{self, Value, json};
use reqwest::{Response, StatusCode};

#[derive(Debug)]
pub enum ApiError {
    /// 连接失败、超时等，用户通常需要检查服务地址或启动服务。
    Unavailable(String),
    /// 非 500 的 HTTP 异常。
    Http(String),
    /// meme-generator 返回的结构化业务错误。
    Remote { code: i64, message: String },
    /// 服务地址或 HTTP 客户端配置无效。
    Config(String),
    /// 返回内容无法解析。
    Invalid(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) => write!(formatter, "无法连接表情生成服务: {message}"),
            Self::Http(message) => write!(formatter, "HTTP 错误: {message}"),
            Self::Remote { code, message } => write!(formatter, "API {code}: {message}"),
            Self::Config(message) => write!(formatter, "配置错误: {message}"),
            Self::Invalid(message) => write!(formatter, "返回数据无效: {message}"),
        }
    }
}

impl ApiError {
    /// 给聊天用户的提示，不包含内部堆栈或凭据。
    pub fn user_message(&self, base_url: &str) -> String {
        match self {
            Self::Unavailable(_) => format!(
                "无法连接表情生成服务 {base_url}。请先启动 meme-generator-rs，或在插件设置里修改服务地址。"
            ),
            Self::Http(message) => format!("表情生成服务返回异常：{message}"),
            Self::Remote { message, .. } => format!("表情生成失败：{message}"),
            Self::Config(message) => format!("表情生成服务配置无效：{message}"),
            Self::Invalid(message) => format!("表情生成服务返回的数据无效：{message}"),
        }
    }
}

/// /meme/infos 中我们需要的字段。
#[derive(Debug, Clone, Deserialize)]
pub struct MemeInfo {
    pub key: String,
    pub params: MemeParams,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub shortcuts: Vec<MemeShortcut>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemeParams {
    pub min_images: usize,
    pub max_images: usize,
    pub min_texts: usize,
    pub max_texts: usize,
    #[serde(default)]
    pub default_texts: Vec<String>,
    #[serde(default)]
    pub options: Vec<MemeOption>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ParserFlags {
    #[serde(default)]
    pub short: bool,
    #[serde(default)]
    pub long: bool,
    #[serde(default)]
    pub short_aliases: Vec<String>,
    #[serde(default)]
    pub long_aliases: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MemeOption {
    Boolean {
        name: String,
        #[serde(default, rename = "default")]
        default_value: Option<bool>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        parser_flags: ParserFlags,
    },
    String {
        name: String,
        #[serde(default, rename = "default")]
        default_value: Option<String>,
        #[serde(default)]
        choices: Option<Vec<String>>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        parser_flags: ParserFlags,
    },
    Integer {
        name: String,
        #[serde(default, rename = "default")]
        default_value: Option<i32>,
        #[serde(default)]
        minimum: Option<i32>,
        #[serde(default)]
        maximum: Option<i32>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        parser_flags: ParserFlags,
    },
    Float {
        name: String,
        #[serde(default, rename = "default")]
        default_value: Option<f32>,
        #[serde(default)]
        minimum: Option<f32>,
        #[serde(default)]
        maximum: Option<f32>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        parser_flags: ParserFlags,
    },
}

impl MemeOption {
    pub fn name(&self) -> &str {
        match self {
            Self::Boolean { name, .. }
            | Self::String { name, .. }
            | Self::Integer { name, .. }
            | Self::Float { name, .. } => name,
        }
    }

    pub fn parser_flags(&self) -> &ParserFlags {
        match self {
            Self::Boolean { parser_flags, .. }
            | Self::String { parser_flags, .. }
            | Self::Integer { parser_flags, .. }
            | Self::Float { parser_flags, .. } => parser_flags,
        }
    }

    pub fn description(&self) -> Option<&str> {
        match self {
            Self::Boolean { description, .. }
            | Self::String { description, .. }
            | Self::Integer { description, .. }
            | Self::Float { description, .. } => description.as_deref(),
        }
    }

    pub fn is_boolean(&self) -> bool {
        matches!(self, Self::Boolean { .. })
    }

    pub fn default_value(&self) -> Option<Value> {
        match self {
            Self::Boolean { default_value, .. } => default_value.map(Value::Bool),
            Self::String { default_value, .. } => default_value.clone().map(Value::String),
            Self::Integer { default_value, .. } => default_value.map(|value| json!(value)),
            Self::Float { default_value, .. } => default_value.map(|value| json!(value)),
        }
    }

    pub fn parse_value(&self, raw: &str) -> Result<Value, String> {
        match self {
            Self::Boolean { .. } => Ok(Value::Bool(true)),
            Self::String { name, choices, .. } => {
                if let Some(choices) = choices
                    && !choices.iter().any(|choice| choice == raw)
                {
                    return Err(format!("选项 {name} 只能是：{}", choices.join("、")));
                }
                Ok(Value::String(raw.to_string()))
            }
            Self::Integer {
                name,
                minimum,
                maximum,
                ..
            } => {
                let value: i32 = raw.parse().map_err(|_| format!("选项 {name} 需要整数"))?;
                if minimum.is_some_and(|minimum| value < minimum)
                    || maximum.is_some_and(|maximum| value > maximum)
                {
                    return Err(format!("选项 {name} 超出允许范围"));
                }
                Ok(json!(value))
            }
            Self::Float {
                name,
                minimum,
                maximum,
                ..
            } => {
                let value: f32 = raw.parse().map_err(|_| format!("选项 {name} 需要数字"))?;
                if minimum.is_some_and(|minimum| value < minimum)
                    || maximum.is_some_and(|maximum| value > maximum)
                {
                    return Err(format!("选项 {name} 超出允许范围"));
                }
                Ok(json!(value))
            }
        }
    }

    pub fn display_default(&self) -> Option<String> {
        self.default_value().map(|value| match value {
            Value::String(value) => value,
            other => other.to_string(),
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemeShortcut {
    pub pattern: String,
    #[serde(default)]
    pub humanized: Option<String>,
    #[serde(default)]
    pub texts: Vec<String>,
    #[serde(default)]
    pub options: Value,
}

#[derive(Debug, Clone)]
pub struct ImageInput {
    pub name: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct ImageResponse {
    image_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub average_duration: Option<f32>,
}

#[derive(Debug, Deserialize)]
struct ImagesResponse {
    image_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    code: i64,
    message: String,
}

/// 一次请求使用的 API 客户端。由命令按当前配置构造。
#[derive(Debug, Clone)]
pub struct MemeApi {
    base_url: String,
    http: PluginHttpClient,
}

impl MemeApi {
    pub fn new(base_url: &str, http: PluginHttpClient) -> Result<Self, ApiError> {
        let base_url = base_url.trim().trim_end_matches('/');
        if base_url.is_empty() {
            return Err(ApiError::Config("服务地址不能为空".into()));
        }
        let lowercase = base_url.to_ascii_lowercase();
        if !(lowercase.starts_with("http://") || lowercase.starts_with("https://")) {
            return Err(ApiError::Config(
                "服务地址必须以 http:// 或 https:// 开头".into(),
            ));
        }
        Ok(Self {
            base_url: base_url.to_string(),
            http,
        })
    }

    pub async fn infos(&self) -> Result<Vec<MemeInfo>, ApiError> {
        self.get_json("/meme/infos").await
    }

    pub async fn version(&self) -> Result<String, ApiError> {
        self.get_text("/meme/version").await
    }

    pub async fn search(&self, query: &str, include_tags: bool) -> Result<Vec<String>, ApiError> {
        let include_tags = if include_tags { "true" } else { "false" };
        let response = self
            .http
            .raw()
            .get(self.url("/meme/search"))
            .query(&[("query", query), ("include_tags", include_tags)])
            .send()
            .await
            .map_err(network)?;
        self.decode_json(response).await
    }

    pub async fn inspect_image(&self, data: &[u8]) -> Result<ImageInfo, ApiError> {
        let image_id = self.upload_image(data).await?;
        self.post_json(
            "/tools/image_operations/inspect",
            &json!({"image_id": image_id}),
        )
        .await
    }

    pub async fn flip_horizontal(&self, data: &[u8]) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("flip_horizontal", data, json!({}))
            .await
    }

    pub async fn flip_vertical(&self, data: &[u8]) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("flip_vertical", data, json!({}))
            .await
    }

    pub async fn rotate(&self, data: &[u8], degrees: Option<f32>) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("rotate", data, json!({"degrees": degrees}))
            .await
    }

    pub async fn resize(
        &self,
        data: &[u8],
        width: Option<i32>,
        height: Option<i32>,
    ) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("resize", data, json!({"width": width, "height": height}))
            .await
    }

    pub async fn crop(
        &self,
        data: &[u8],
        left: Option<i32>,
        top: Option<i32>,
        right: Option<i32>,
        bottom: Option<i32>,
    ) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation(
            "crop",
            data,
            json!({
                "left": left,
                "top": top,
                "right": right,
                "bottom": bottom
            }),
        )
        .await
    }

    pub async fn grayscale(&self, data: &[u8]) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("grayscale", data, json!({}))
            .await
    }

    pub async fn invert(&self, data: &[u8]) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("invert", data, json!({})).await
    }

    pub async fn merge_horizontal(&self, images: &[Vec<u8>]) -> Result<Vec<u8>, ApiError> {
        self.multi_image_operation("merge_horizontal", images, json!({}))
            .await
    }

    pub async fn merge_vertical(&self, images: &[Vec<u8>]) -> Result<Vec<u8>, ApiError> {
        self.multi_image_operation("merge_vertical", images, json!({}))
            .await
    }

    pub async fn gif_split(&self, data: &[u8]) -> Result<Vec<Vec<u8>>, ApiError> {
        let image_id = self.upload_image(data).await?;
        let response: ImagesResponse = self
            .post_json(
                "/tools/image_operations/gif_split",
                &json!({"image_id": image_id}),
            )
            .await?;
        self.fetch_image_ids(&response.image_ids).await
    }

    pub async fn gif_merge(
        &self,
        images: &[Vec<u8>],
        duration: Option<f32>,
    ) -> Result<Vec<u8>, ApiError> {
        self.multi_image_operation("gif_merge", images, json!({"duration": duration}))
            .await
    }

    pub async fn gif_reverse(&self, data: &[u8]) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("gif_reverse", data, json!({}))
            .await
    }

    pub async fn gif_change_duration(
        &self,
        data: &[u8],
        duration: f32,
    ) -> Result<Vec<u8>, ApiError> {
        self.single_image_operation("gif_change_duration", data, json!({"duration": duration}))
            .await
    }

    async fn single_image_operation(
        &self,
        name: &str,
        data: &[u8],
        mut payload: Value,
    ) -> Result<Vec<u8>, ApiError> {
        let image_id = self.upload_image(data).await?;
        payload["image_id"] = json!(image_id);
        let response: ImageResponse = self
            .post_json(&format!("/tools/image_operations/{name}"), &payload)
            .await?;
        self.get_bytes(&format!("/image/{}", response.image_id))
            .await
    }

    async fn multi_image_operation(
        &self,
        name: &str,
        images: &[Vec<u8>],
        mut payload: Value,
    ) -> Result<Vec<u8>, ApiError> {
        let mut image_ids = Vec::with_capacity(images.len());
        for image in images {
            image_ids.push(self.upload_image(image).await?);
        }
        payload["image_ids"] = json!(image_ids);
        let response: ImageResponse = self
            .post_json(&format!("/tools/image_operations/{name}"), &payload)
            .await?;
        self.get_bytes(&format!("/image/{}", response.image_id))
            .await
    }

    async fn fetch_image_ids(&self, ids: &[String]) -> Result<Vec<Vec<u8>>, ApiError> {
        let mut images = Vec::with_capacity(ids.len());
        for id in ids {
            images.push(self.get_bytes(&format!("/image/{id}")).await?);
        }
        Ok(images)
    }

    /// 上传图片并生成一张表情，返回最终图片字节。
    pub async fn generate(
        &self,
        key: &str,
        texts: &[String],
        images: &[ImageInput],
        options: &Value,
    ) -> Result<Vec<u8>, ApiError> {
        let mut uploaded = Vec::with_capacity(images.len());
        for image in images {
            let image_id = self.upload_image(&image.data).await?;
            uploaded.push(json!({"name": image.name, "id": image_id}));
        }

        let payload = json!({
            "images": uploaded,
            "texts": texts,
            "options": options,
        });
        let response: ImageResponse = self.post_json(&format!("/memes/{key}"), &payload).await?;
        self.get_bytes(&format!("/image/{}", response.image_id))
            .await
    }

    async fn upload_image(&self, data: &[u8]) -> Result<String, ApiError> {
        let payload = json!({
            "type": "data",
            "data": STANDARD.encode(data),
        });
        let response: ImageResponse = self.post_json("/image/upload", &payload).await?;
        Ok(response.image_id)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        let response = self
            .http
            .raw()
            .get(self.url(path))
            .send()
            .await
            .map_err(network)?;
        self.decode_json(response).await
    }

    async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, ApiError> {
        let response = self
            .http
            .raw()
            .post(self.url(path))
            .json(body)
            .send()
            .await
            .map_err(network)?;
        self.decode_json(response).await
    }

    async fn get_text(&self, path: &str) -> Result<String, ApiError> {
        let response = self
            .http
            .raw()
            .get(self.url(path))
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        let text = response.text().await.map_err(network)?;
        if !status.is_success() {
            return Err(remote_error(status, text.as_bytes()));
        }
        Ok(text)
    }

    async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, ApiError> {
        let response = self
            .http
            .raw()
            .get(self.url(path))
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(network)?;
        if !status.is_success() {
            return Err(remote_error(status, &bytes));
        }
        if bytes.is_empty() {
            return Err(ApiError::Invalid("服务返回了空图片".into()));
        }
        Ok(bytes.to_vec())
    }

    async fn decode_json<T: DeserializeOwned>(&self, response: Response) -> Result<T, ApiError> {
        let status = response.status();
        let bytes = response.bytes().await.map_err(network)?;
        if !status.is_success() {
            return Err(remote_error(status, &bytes));
        }
        serde_json::from_slice(&bytes)
            .map_err(|error| ApiError::Invalid(format!("JSON 解析失败: {error}")))
    }
}

fn network(error: reqwest::Error) -> ApiError {
    ApiError::Unavailable(error.to_string())
}

fn remote_error(status: StatusCode, bytes: &[u8]) -> ApiError {
    if status == StatusCode::INTERNAL_SERVER_ERROR
        && let Ok(error) = serde_json::from_slice::<ErrorEnvelope>(bytes)
    {
        return ApiError::Remote {
            code: error.code,
            message: error.message,
        };
    }
    let body = String::from_utf8_lossy(bytes);
    let body = body.trim();
    if body.is_empty() {
        ApiError::Http(format!("HTTP {}", status.as_u16()))
    } else {
        ApiError::Http(format!(
            "HTTP {}: {}",
            status.as_u16(),
            body.chars().take(200).collect::<String>()
        ))
    }
}

/// 只保留 API 需要用到的配置，避免把整套配置传进客户端。
pub fn build_http(
    base: &PluginHttpClient,
    timeout: Duration,
) -> Result<PluginHttpClient, ApiError> {
    base.rebuild_builder()
        .timeout(timeout)
        .try_build()
        .map_err(|error| ApiError::Config(format!("HTTP 客户端构造失败: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_base_urls() {
        let http = PluginHttpClient::new();
        assert!(MemeApi::new("", http.clone()).is_err());
        assert!(MemeApi::new("127.0.0.1:2233", http.clone()).is_err());
        assert!(MemeApi::new("ftp://127.0.0.1:2233", http).is_err());
    }

    #[test]
    fn trims_trailing_slash_and_parses_infos() {
        let _api = MemeApi::new("http://127.0.0.1:2233/", PluginHttpClient::new()).unwrap();
        let info: MemeInfo = serde_json::from_value(json!({
            "key": "petpet",
            "params": {
                "min_images": 1,
                "max_images": 1,
                "min_texts": 0,
                "max_texts": 0,
                "default_texts": [],
                "options": []
            },
            "keywords": ["摸", "摸摸"],
            "tags": ["动图"]
        }))
        .unwrap();
        assert_eq!(info.key, "petpet");
        assert_eq!(info.params.max_images, 1);
        assert_eq!(info.keywords, ["摸", "摸摸"]);
    }

    #[test]
    fn remote_errors_keep_server_message() {
        let error = remote_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"code":551,"message":"文字数量不符","data":{"min":1,"max":1,"actual":0}}"#
                .as_bytes(),
        );
        match error {
            ApiError::Remote { code, message } => {
                assert_eq!(code, 551);
                assert_eq!(message, "文字数量不符");
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let error = remote_error(StatusCode::NOT_FOUND, b"Meme not found");
        match error {
            ApiError::Http(message) => assert!(message.contains("Meme not found")),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "需要本机 2233 端口运行 meme-generator"]
    async fn live_image_operations() {
        let api = MemeApi::new(
            "http://127.0.0.1:2233",
            PluginHttpClient::builder()
                .timeout(Duration::from_secs(30))
                .build(),
        )
        .unwrap();
        let png = crate::test_support::sample_png();
        let info = api.inspect_image(&png).await.unwrap();
        assert_eq!((info.width, info.height), (2, 2));

        let flipped = api.flip_horizontal(&png).await.unwrap();
        assert!(!flipped.is_empty());
        let resized = api.resize(&png, Some(4), Some(4)).await.unwrap();
        assert!(!resized.is_empty());
        let cropped = api
            .crop(&png, Some(0), Some(0), Some(1), Some(1))
            .await
            .unwrap();
        assert!(!cropped.is_empty());
        let gray = api.grayscale(&png).await.unwrap();
        assert!(!gray.is_empty());
    }

    #[tokio::test]
    async fn generate_uploads_images_and_reads_result() {
        use crate::test_support::start_mock;

        let mock = start_mock().await;
        let client = PluginHttpClient::builder()
            .timeout(Duration::from_secs(5))
            .build();
        let api = MemeApi::new(&mock.base_url, client).unwrap();
        let image = ImageInput {
            name: "image1".into(),
            data: mock.image(),
        };

        let result = api
            .generate("test", &["hi".to_string()], &[image], &json!({}))
            .await
            .unwrap();
        assert_eq!(result, mock.image());

        let requests = mock.requests();
        assert!(requests.iter().all(|request| request.method == "POST"));
        let upload = requests
            .iter()
            .find(|request| request.path == "/image/upload")
            .expect("upload request");
        let body = upload.body.as_ref().unwrap();
        assert_eq!(body["type"], "data");
        assert!(body["data"].as_str().unwrap().starts_with("iVBOR"));

        let generate = requests
            .iter()
            .find(|request| request.path == "/memes/test")
            .expect("generate request");
        let body = generate.body.as_ref().unwrap();
        assert_eq!(body["images"][0]["id"], "uploaded");
        assert_eq!(body["images"][0]["name"], "image1");
        assert_eq!(body["texts"], json!(["hi"]));
    }

    #[test]
    fn user_messages_are_actionable() {
        let error = ApiError::Unavailable("connection refused".into());
        assert!(
            error
                .user_message("http://127.0.0.1:2233")
                .contains("先启动")
        );
        let error = ApiError::Remote {
            code: 551,
            message: "文字数量不符".into(),
        };
        assert!(error.user_message("x").contains("文字数量不符"));
    }
}
