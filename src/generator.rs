//! 自动安装并启动本机 meme-generator。
//!
//! 只在服务地址指向本机、服务当前不可达且配置开启时执行。下载官方固定版本
//! release，校验 SHA-256，解压到插件数据目录，先下载表情资源，再启动子进程。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use tokio::process::Child;
use tokio::sync::Mutex;

use super::api::{MemeApi, build_http};
use super::config::Config;
use nuono_plugin::PluginContext;
use nuono_plugin::tracing;

const RELEASE_API: &str =
    "https://api.github.com/repos/MemeCrafters/meme-generator-rs/releases/latest";
pub(crate) const FALLBACK_VERSION: &str = "v0.2.3";

#[derive(Clone)]
struct Asset {
    url: String,
    sha256: String,
    binary: &'static str,
    version: String,
}

#[derive(Clone, Copy)]
struct PlatformAsset {
    archive: &'static str,
    binary: &'static str,
}

fn platform_asset() -> Option<PlatformAsset> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        return Some(PlatformAsset {
            archive: "meme-generator-cli-windows-x86_64.zip",
            binary: "meme.exe",
        });
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return Some(PlatformAsset {
            archive: "meme-generator-cli-linux-x86_64.zip",
            binary: "meme",
        });
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        return Some(PlatformAsset {
            archive: "meme-generator-cli-linux-aarch64.zip",
            binary: "meme",
        });
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        return Some(PlatformAsset {
            archive: "meme-generator-cli-macos-x86_64.zip",
            binary: "meme",
        });
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return Some(PlatformAsset {
            archive: "meme-generator-cli-macos-aarch64.zip",
            binary: "meme",
        });
    }
    #[allow(unreachable_code)]
    None
}

fn fallback_asset() -> Option<Asset> {
    let platform = platform_asset()?;
    let sha256 = match platform.archive {
        "meme-generator-cli-windows-x86_64.zip" => {
            "a8cae60d7d56c965ef0f6c8906c4c14ab0d6d07aef985d6ba62a499c875857a1"
        }
        "meme-generator-cli-linux-x86_64.zip" => {
            "e1fad7efd39e6ba51d422f42db1602ff50bfb709fc438d39280043884c2f731c"
        }
        "meme-generator-cli-linux-aarch64.zip" => {
            "7f71382017a9bfdc7eb696a575e7ce524fafb666aa7907191f5907b92870127a"
        }
        "meme-generator-cli-macos-x86_64.zip" => {
            "494c5191019b93b39aa82ec3bb49baab30c32e76bd39c7b626fe20a4e5ea9136"
        }
        "meme-generator-cli-macos-aarch64.zip" => {
            "20b7da03da4fed206b0b0e3ef34094dfac433e380f444891f2e586318bf186a3"
        }
        _ => return None,
    };
    Some(Asset {
        url: format!(
            "https://github.com/MemeCrafters/meme-generator-rs/releases/download/{FALLBACK_VERSION}/{}",
            platform.archive
        ),
        sha256: sha256.to_string(),
        binary: platform.binary,
        version: FALLBACK_VERSION.to_string(),
    })
}

async fn latest_asset(context: &PluginContext) -> Option<Asset> {
    let platform = platform_asset()?;
    let http = build_http(context.http(), Duration::from_secs(20)).ok()?;
    let response = match http
        .raw()
        .get(RELEASE_API)
        .header("User-Agent", "nuono-plugin-memes-api")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(error = %error, "查询 meme-generator 最新版本失败，使用回退版本");
            return None;
        }
    };
    if !response.status().is_success() {
        tracing::warn!(status = %response.status(), "查询 meme-generator 最新版本失败");
        return None;
    }
    let value: nuono_plugin::Value = match response.json().await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(error = %error, "解析 meme-generator 最新版本失败");
            return None;
        }
    };
    let version = value.get("tag_name")?.as_str()?.to_string();
    let release_asset =
        value.get("assets")?.as_array()?.iter().find(|asset| {
            asset.get("name").and_then(|name| name.as_str()) == Some(platform.archive)
        })?;
    let digest = release_asset
        .get("digest")
        .and_then(|digest| digest.as_str())?
        .strip_prefix("sha256:")?
        .to_string();
    let url = release_asset
        .get("browser_download_url")
        .and_then(|url| url.as_str())?
        .to_string();
    Some(Asset {
        url,
        sha256: digest,
        binary: platform.binary,
        version,
    })
}

#[derive(Default)]
pub(crate) struct GeneratorManager {
    child: Mutex<Option<Child>>,
    install_lock: Mutex<()>,
}

pub(crate) async fn will_auto_install(context: &PluginContext, config: &Config) -> bool {
    config.backend_type() != "py"
        && config.auto_install
        && local_endpoint(&config.api_url).is_some()
        && !probe(context, config).await
}

pub(crate) async fn ensure(
    manager: &GeneratorManager,
    context: &PluginContext,
    config: &Config,
) -> Result<()> {
    if !config.auto_install || config.backend_type() == "py" {
        return Ok(());
    }
    let Some((host, port)) = local_endpoint(&config.api_url) else {
        return Ok(());
    };
    if probe(context, config).await {
        return Ok(());
    }

    let _guard = manager.install_lock.lock().await;
    if probe(context, config).await {
        return Ok(());
    }

    let asset = match latest_asset(context).await {
        Some(asset) => asset,
        None => fallback_asset().ok_or_else(|| {
            anyhow!("当前平台没有可用的 meme-generator 自动安装包，请手动部署并配置 api_url")
        })?,
    };
    let data_dir = context.data_dir().join("meme-generator");
    let binary = ensure_binary(context, &data_dir, &asset).await?;
    let home = data_dir.join("home");
    ensure_resources(&binary, &home, &asset.version).await?;

    stop(manager).await;
    let mut child = spawn_server(&binary, &home, &host, port)?;
    wait_ready(context, config, &mut child).await?;
    *manager.child.lock().await = Some(child);
    tracing::info!(
        binary = %binary.display(),
        version = %asset.version,
        port,
        "meme-generator 已启动"
    );
    Ok(())
}

pub(crate) async fn stop(manager: &GeneratorManager) {
    let mut guard = manager.child.lock().await;
    if let Some(mut child) = guard.take() {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}

fn local_endpoint(api_url: &str) -> Option<(String, u16)> {
    let url = reqwest::Url::parse(api_url).ok()?;
    if url.scheme() != "http" || !matches!(url.path(), "" | "/") {
        return None;
    }
    let host = match url.host_str()? {
        "127.0.0.1" | "localhost" => "127.0.0.1".to_string(),
        "::1" => "::1".to_string(),
        _ => return None,
    };
    Some((host, url.port()?))
}

async fn probe(context: &PluginContext, config: &Config) -> bool {
    let Ok(http) = build_http(context.http(), Duration::from_secs(2)) else {
        return false;
    };
    MemeApi::detect(&config.api_url, http, config.backend_type())
        .await
        .is_ok()
}

async fn ensure_binary(context: &PluginContext, data_dir: &Path, asset: &Asset) -> Result<PathBuf> {
    let binary = data_dir.join(asset.binary);
    let version_file = data_dir.join(".version");
    let installed_version = tokio::fs::read_to_string(&version_file).await.ok();
    if binary.is_file()
        && installed_version.as_deref() == Some(asset.version.as_str())
        && tokio::fs::metadata(&binary)
            .await
            .map(|metadata| metadata.len() > 1_000_000)
            .unwrap_or(false)
    {
        return Ok(binary);
    }

    tokio::fs::create_dir_all(data_dir)
        .await
        .with_context(|| format!("创建目录失败: {}", data_dir.display()))?;
    tracing::info!(version = %asset.version, "下载 meme-generator");
    let http = build_http(context.http(), Duration::from_secs(600))
        .map_err(|error| anyhow!("构造下载客户端失败: {error}"))?;
    let response = http
        .raw()
        .get(&asset.url)
        .send()
        .await
        .with_context(|| format!("下载失败: {}", asset.url))?;
    if !response.status().is_success() {
        bail!("下载 meme-generator 失败: HTTP {}", response.status());
    }
    let bytes = response
        .bytes()
        .await
        .context("读取 meme-generator 下载内容失败")?;
    let digest = hex::encode(Sha256::digest(&bytes));
    if !digest.eq_ignore_ascii_case(&asset.sha256) {
        bail!(
            "meme-generator 校验失败: 期望 {}，实际 {digest}",
            asset.sha256
        );
    }

    let binary = extract_binary(&bytes, asset, data_dir).await?;
    tokio::fs::write(&version_file, &asset.version)
        .await
        .context("写入 meme-generator 版本标记失败")?;
    Ok(binary)
}

async fn extract_binary(bytes: &[u8], asset: &Asset, data_dir: &Path) -> Result<PathBuf> {
    let binary = data_dir.join(asset.binary);
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .context("解析 meme-generator 压缩包失败")?;
    let index = (0..archive.len()).find(|index| {
        archive
            .by_index(*index)
            .map(|entry| {
                entry
                    .name()
                    .map(|name| name.ends_with(asset.binary))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    });
    let mut entry = archive
        .by_index(index.ok_or_else(|| anyhow!("压缩包中缺少 {}", asset.binary))?)
        .context("读取 meme-generator 可执行文件失败")?;
    let mut data = Vec::new();
    entry
        .read_to_end(&mut data)
        .context("解压 meme-generator 失败")?;

    let temporary = data_dir.join(format!("{}.tmp", asset.binary));
    tokio::fs::write(&temporary, &data)
        .await
        .context("写入 meme-generator 临时文件失败")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = tokio::fs::metadata(&temporary).await?.permissions();
        permissions.set_mode(0o755);
        tokio::fs::set_permissions(&temporary, permissions).await?;
    }
    tokio::fs::rename(&temporary, &binary)
        .await
        .context("安装 meme-generator 可执行文件失败")?;
    Ok(binary)
}

async fn ensure_resources(binary: &Path, home: &Path, version: &str) -> Result<()> {
    let marker = home.join(".nuono-resources-ready");
    let installed_version = tokio::fs::read_to_string(&marker).await.ok();
    if marker.is_file()
        && home.join("images").is_dir()
        && home.join("fonts").is_dir()
        && installed_version.as_deref() == Some(version)
    {
        return Ok(());
    }
    tokio::fs::create_dir_all(home)
        .await
        .with_context(|| format!("创建资源目录失败: {}", home.display()))?;
    tracing::info!("首次运行需要下载表情资源，可能需要数分钟");
    let mut command = tokio::process::Command::new(binary);
    command
        .arg("download")
        .env("MEME_HOME", home)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = tokio::time::timeout(Duration::from_secs(1800), command.status())
        .await
        .context("下载表情资源超时（30 分钟）")?
        .context("启动资源下载失败")?;
    if !status.success() {
        bail!("下载表情资源失败: {status}");
    }
    tokio::fs::write(&marker, version)
        .await
        .context("写入资源完成标记失败")?;
    Ok(())
}

fn spawn_server(binary: &Path, home: &Path, host: &str, port: u16) -> Result<Child> {
    let mut command = tokio::process::Command::new(binary);
    command
        .arg("run")
        .arg("--host")
        .arg(host)
        .arg("--port")
        .arg(port.to_string())
        .env("MEME_HOME", home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
        .spawn()
        .with_context(|| format!("启动 meme-generator 失败: {}", binary.display()))
}

async fn wait_ready(context: &PluginContext, config: &Config, child: &mut Child) -> Result<()> {
    for _ in 0..120 {
        if probe(context, config).await {
            return Ok(());
        }
        if let Some(status) = child.try_wait().context("检查 meme-generator 进程失败")? {
            bail!("meme-generator 启动后立即退出: {status}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let _ = child.start_kill();
    bail!("meme-generator 启动超时，请检查端口和日志")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_http_with_explicit_port_is_auto_managed() {
        assert_eq!(
            local_endpoint("http://127.0.0.1:2233"),
            Some(("127.0.0.1".to_string(), 2233))
        );
        assert_eq!(
            local_endpoint("http://localhost:2233/"),
            Some(("127.0.0.1".to_string(), 2233))
        );
        assert!(local_endpoint("https://127.0.0.1:2233").is_none());
        assert!(local_endpoint("http://example.com:2233").is_none());
        assert!(local_endpoint("http://127.0.0.1:2233/api").is_none());
        assert!(local_endpoint("http://127.0.0.1").is_none());
    }

    #[tokio::test]
    async fn extracts_binary_from_zip() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("nuono-meme-test-{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file("meme.exe", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"fake-binary").unwrap();
        let archive = writer.finish().unwrap().into_inner();
        let asset = Asset {
            url: "unused".to_string(),
            sha256: "unused".to_string(),
            binary: "meme.exe",
            version: "unused".to_string(),
        };

        let binary = extract_binary(&archive, &asset, &dir).await.unwrap();
        assert_eq!(tokio::fs::read(&binary).await.unwrap(), b"fake-binary");
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "需要访问 GitHub API"]
    async fn live_latest_release_has_platform_asset() {
        let host = nuono_plugin_test::TestHost::new().unwrap();
        let context = host
            .context("memes-latest", nuono_plugin::serde_json::json!({}))
            .unwrap();
        let asset = latest_asset(&context).await.expect("latest release asset");
        assert!(asset.version.starts_with('v'), "{}", asset.version);
        assert!(asset.url.contains(&asset.version));
        assert!(!asset.sha256.is_empty());
    }

    #[test]
    fn current_platform_has_a_pinned_release() {
        assert!(fallback_asset().is_some());
    }
}
