//! 测试用的本地 meme-generator 替身，不访问外网。
//!
//! 只实现插件实际调用到的路由，并记录上传/生成请求体，方便断言文字和图片参数。

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use nuono_plugin::serde_json::{Value, json};
use tokio::net::TcpListener;

const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP8zwACTGCSAQANHQEDgslx/wAAAABJRU5ErkJggg==";

#[derive(Debug, Clone)]
pub(crate) struct MockRequest {
    pub method: String,
    pub path: String,
    pub body: Option<Value>,
}

#[derive(Clone)]
struct MockState {
    requests: Arc<Mutex<Vec<MockRequest>>>,
    infos: Arc<Vec<Value>>,
    image: Arc<Vec<u8>>,
}

impl MockState {
    fn record(&self, method: &str, path: impl Into<String>, body: Option<Value>) {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(MockRequest {
                method: method.to_string(),
                path: path.into(),
                body,
            });
    }
}

pub(crate) struct MockApi {
    pub base_url: String,
    state: MockState,
}

impl MockApi {
    pub fn requests(&self) -> Vec<MockRequest> {
        self.state
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn image(&self) -> Vec<u8> {
        self.state.image.as_ref().clone()
    }
}

pub(crate) fn sample_png() -> Vec<u8> {
    STANDARD.decode(PNG_BASE64).unwrap()
}

pub(crate) async fn start_mock() -> MockApi {
    start_mock_with(default_infos()).await
}

pub(crate) async fn start_mock_with(meme_infos: Vec<Value>) -> MockApi {
    let state = MockState {
        requests: Arc::new(Mutex::new(Vec::new())),
        infos: Arc::new(meme_infos),
        image: Arc::new(sample_png()),
    };

    let app = Router::new()
        .route("/meme/infos", get(infos))
        .route("/meme/version", get(version))
        .route("/meme/search", get(search))
        .route("/image/upload", post(upload))
        .route("/image/result", get(image))
        .route("/tools/image_operations/inspect", post(inspect))
        .route("/tools/image_operations/flip_horizontal", post(operation))
        .route("/memes/{key}", post(generate))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    MockApi {
        base_url: format!("http://{address}"),
        state,
    }
}

pub(crate) async fn start_python_mock() -> MockApi {
    let state = MockState {
        requests: Arc::new(Mutex::new(Vec::new())),
        infos: Arc::new(Vec::new()),
        image: Arc::new(sample_png()),
    };
    let app = Router::new()
        .route("/memes/keys", get(python_keys))
        .route("/memes/pytest/info", get(python_info))
        .route("/memes/pytest/", post(python_generate))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    MockApi {
        base_url: format!("http://{address}"),
        state,
    }
}

async fn python_keys() -> Json<Value> {
    Json(json!(["pytest"]))
}

async fn python_info() -> Json<Value> {
    Json(json!({
        "key": "pytest",
        "params_type": {
            "min_images": 0,
            "max_images": 1,
            "min_texts": 0,
            "max_texts": 2,
            "default_texts": ["默认"],
            "args_type": {
                "args_model": {
                    "properties": {
                        "mood": {"type": "string", "enum": ["normal", "happy"], "description": "情绪"}
                    }
                },
                "parser_options": [
                    {"names": ["--mood"], "dest": "mood", "default": "normal", "help_text": "测试选项"}
                ]
            }
        },
        "keywords": ["测测"],
        "shortcuts": [{"humanized": "开心测", "args": ["--mood", "happy"]}],
        "tags": ["文字"]
    }))
}

async fn python_generate(State(state): State<MockState>) -> Response {
    state.record("POST", "/memes/pytest/", None);
    ([(CONTENT_TYPE, "image/png")], state.image.as_ref().clone()).into_response()
}

pub(crate) fn default_infos() -> Vec<Value> {
    vec![test_info(), need_image_info()]
}

pub(crate) fn fail_info() -> Value {
    json!({
        "key": "fail",
        "params": {
            "min_images": 0,
            "max_images": 0,
            "min_texts": 0,
            "max_texts": 1,
            "default_texts": [],
            "options": []
        },
        "keywords": ["错误"],
        "tags": []
    })
}

fn test_info() -> Value {
    json!({
        "key": "test",
        "params": {
            "min_images": 0,
            "max_images": 0,
            "min_texts": 1,
            "max_texts": 2,
            "default_texts": ["默认文字"],
            "options": [
                {
                    "type": "string",
                    "name": "mood",
                    "default": "normal",
                    "choices": ["normal", "happy"],
                    "description": "测试选项",
                    "parser_flags": {"long": true}
                }
            ]
        },
        "keywords": ["测试", "test"],
        "shortcuts": [
            {"pattern": "开心测试", "texts": [], "options": {"mood": "happy"}}
        ],
        "tags": ["文字"]
    })
}

fn need_image_info() -> Value {
    json!({
        "key": "needimage",
        "params": {
            "min_images": 1,
            "max_images": 1,
            "min_texts": 0,
            "max_texts": 0,
            "default_texts": [],
            "options": []
        },
        "keywords": ["要图"],
        "tags": ["图片"]
    })
}

async fn infos(State(state): State<MockState>) -> Json<Value> {
    Json(Value::Array(state.infos.as_ref().clone()))
}

async fn version() -> &'static str {
    "test-1.0"
}

async fn search() -> Json<Value> {
    Json(json!(["test"]))
}

async fn upload(State(state): State<MockState>, Json(body): Json<Value>) -> Json<Value> {
    state.record("POST", "/image/upload", Some(body));
    Json(json!({"image_id": "uploaded"}))
}

async fn image(State(state): State<MockState>) -> impl IntoResponse {
    ([(CONTENT_TYPE, "image/png")], state.image.as_ref().clone())
}

async fn inspect(State(state): State<MockState>, Json(body): Json<Value>) -> Json<Value> {
    state.record("POST", "/tools/image_operations/inspect", Some(body));
    Json(json!({"width": 2, "height": 2, "average_duration": 0.1}))
}

async fn operation(State(state): State<MockState>, Json(body): Json<Value>) -> Json<Value> {
    state.record(
        "POST",
        "/tools/image_operations/flip_horizontal",
        Some(body),
    );
    Json(json!({"image_id": "result"}))
}

async fn generate(
    State(state): State<MockState>,
    Path(key): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    state.record("POST", format!("/memes/{key}"), Some(body));
    if key == "fail" {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "code": 551,
                "message": "文字数量不符",
                "data": {"min": 1, "max": 1, "actual": 0}
            })),
        )
            .into_response();
    }
    Json(json!({"image_id": "result"})).into_response()
}
