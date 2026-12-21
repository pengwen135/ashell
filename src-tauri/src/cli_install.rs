//! CLI 一键安装：从 GitHub Release 下载与当前应用**同版本**的 ashell-cli 原始
//! 二进制，落到 `~/.ashell/bin/` 下并赋予执行权限（Unix）。
//!
//! 仅查找本 fork 的同版原始资产 `ashell-cli_{version}_{os}_{arch}[.exe]`。
//! 仅发布便携 ZIP 时，桌面端会收到 CLI_RELEASE_UNAVAILABLE。

use std::path::PathBuf;

use tauri::{Emitter, Manager};

/// 内置 SKILL.md（tauri resource，随安装包分发；构建期由
/// scripts/sync-skill-resource.mjs 复制到 src-tauri/resources/）
fn skill_source(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .resolve(
            "resources/agent/skills/ashell-cli/SKILL.md",
            tauri::path::BaseDirectory::Resource,
        )
        .map_err(|e| format!("无法定位内置技能文档：{e}"))
}

/// `~/.ashell/bin/ashell-cli[.exe]`
fn bin_path() -> Result<PathBuf, String> {
    let ext = if cfg!(windows) { ".exe" } else { "" };
    Ok(crate::config::app_dir()
        .map_err(|e| e.to_string())?
        .join("bin")
        .join(format!("ashell-cli{ext}")))
}

/// 平台 → Release 资产命名段
fn asset_name() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let (os, arch, ext) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => ("macos", "arm64", ""),
        ("macos", "x86_64") => ("macos", "x64", ""),
        ("linux", "x86_64") => ("linux", "x64", ""),
        ("linux", "aarch64") => ("linux", "arm64", ""),
        ("windows", "x86_64") => ("windows", "x64", ".exe"),
        ("windows", "aarch64") => ("windows", "arm64", ".exe"),
        // 其他平台沿用 Rust 平台名。
        _ => (
            std::env::consts::OS,
            std::env::consts::ARCH,
            if cfg!(windows) { ".exe" } else { "" },
        ),
    };
    format!("ashell-cli_{version}_{os}_{arch}{ext}")
}

/// 已安装则返回路径；未安装返回 `None`
#[tauri::command]
pub async fn check_cli_installed() -> Result<Option<String>, String> {
    let path = bin_path()?;
    Ok(path.is_file().then(|| path.to_string_lossy().into_owned()))
}

/// 下载进度事件：received 已收字节，total 总字节（Content-Length 缺失时为 null）
#[derive(Clone, serde::Serialize)]
struct DownloadProgress {
    received: u64,
    total: Option<u64>,
}

fn release_url() -> String {
    let tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    format!(
        "{}/releases/download/{tag}/{}",
        crate::FORK_URL,
        asset_name()
    )
}

// 只接受 GitHub 的 HTTPS 资产分发地址，拒绝重定向到其他仓库。
fn is_asset_redirect(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
}

fn download_error(err: reqwest::Error) -> String {
    // 资产重定向地址可能包含临时签名参数。
    format!("下载失败：{}", err.without_url())
}

/// 下载并安装与本应用同版本的 ashell-cli，返回安装路径。
#[tauri::command]
pub async fn install_cli(app: tauri::AppHandle) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() <= 3 && is_asset_redirect(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(download_error)?;
    let resp = client
        .get(release_url())
        .send()
        .await
        .map_err(download_error)?;
    install_response(resp, bin_path, |progress| {
        let _ = app.emit("cli-install-progress", progress);
    })
    .await
}

async fn install_response(
    mut resp: reqwest::Response,
    destination: impl FnOnce() -> Result<PathBuf, String>,
    progress: impl Fn(DownloadProgress),
) -> Result<String, String> {
    use reqwest::StatusCode;
    use std::io::Write;

    match resp.status() {
        StatusCode::NOT_FOUND | StatusCode::GONE => return Err("CLI_RELEASE_UNAVAILABLE".into()),
        StatusCode::OK => {}
        status => return Err(format!("下载失败（HTTP {status}）")),
    }
    let total = resp.content_length();
    let mut buf = Vec::new();
    let mut received: u64 = 0;
    let mut last_emit: u64 = 0;
    while let Some(chunk) = resp.chunk().await.map_err(download_error)? {
        received += chunk.len() as u64;
        buf.extend_from_slice(&chunk);
        // 限流广播：每 256KB 或收尾时发一次，避免事件风暴
        if received - last_emit >= 256 * 1024 {
            last_emit = received;
            progress(DownloadProgress { received, total });
        }
    }
    if buf.is_empty() {
        return Err("下载失败：响应为空".into());
    }
    if total.is_some_and(|n| n != received) {
        return Err("下载失败：响应不完整".into());
    }
    progress(DownloadProgress { received, total });

    // 下载完成后才访问安装目录。同目录临时文件写入和授权成功后再替换旧版。
    let path = destination()?;
    let dir = path
        .parent()
        .ok_or_else(|| "无法确定安装目录".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败：{e}"))?;
    let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(|e| format!("写入失败：{e}"))?;
    staged
        .write_all(&buf)
        .map_err(|e| format!("写入失败：{e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("设置执行权限失败：{e}"))?;
    }
    staged
        .persist(&path)
        .map_err(|e| format!("安装失败：{}", e.error))?;

    log::info!(
        "ashell-cli installed: {} ({} bytes)",
        path.display(),
        buf.len()
    );
    Ok(path.to_string_lossy().into_owned())
}

/// 把 `~/.ashell/bin` 加入用户的 PATH 配置，返回给用户看的状态文案。
/// 幂等：重复调用不重复添加。
#[tauri::command]
pub async fn add_cli_to_path() -> Result<String, String> {
    #[cfg(unix)]
    {
        let home = std::env::var("HOME").map_err(|_| "无法确定用户主目录".to_string())?;
        let shell = std::env::var("SHELL").unwrap_or_default();
        let (rc, export) = if shell.ends_with("zsh") {
            (
                format!("{home}/.zshrc"),
                format!(r#"export PATH="{home}/.ashell/bin:$PATH""#),
            )
        } else if shell.ends_with("bash") {
            (
                format!("{home}/.bashrc"),
                format!(r#"export PATH="{home}/.ashell/bin:$PATH""#),
            )
        } else {
            return Err(format!(
                "未能识别默认 shell（{shell:?}）。请手动把 export PATH=\"{home}/.ashell/bin:$PATH\" 加到你的 shell 配置里"
            ));
        };
        let content = std::fs::read_to_string(&rc).unwrap_or_default();
        if content.contains(".ashell/bin") {
            return Ok(format!("已在 {rc} 中，无需重复添加"));
        }
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&rc)
            .and_then(|mut f| {
                f.write_all(format!("\n# added by AShell (ashell-cli)\n{export}\n").as_bytes())
            })
            .map_err(|e| format!("写入 {rc} 失败：{e}"))?;
        return Ok(format!(
            "已写入 {rc}；新开的终端生效，当前终端请先执行 source {rc}"
        ));
    }

    #[cfg(windows)]
    {
        let dir = bin_path()?
            .parent()
            .ok_or_else(|| "无法确定安装目录".to_string())?
            .to_string_lossy()
            .into_owned();
        // 读改写走 PowerShell：DoNotExpandEnvironmentNames 保持 %VAR% 原样，
        // SetValue 保留注册表原值类型（REG_EXPAND_SZ 不被降级成 REG_SZ）
        let dir_ps = dir.replace('\'', "''");
        let script = format!(
            "$dir = '{dir_ps}'; \
             $reg = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true); \
             if ($null -eq $reg) {{ throw 'registry open failed' }}; \
             $val = $reg.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames); \
             if ($val -like '*\\.ashell\\bin*') {{ Write-Output 'exists' }} else {{ \
               if ([string]::IsNullOrEmpty($val)) {{ \
                 $reg.SetValue('Path', $dir, [Microsoft.Win32.RegistryValueKind]::ExpandString) \
               }} else {{ \
                 $kind = $reg.GetValueKind('Path'); $reg.SetValue('Path', \"$val;$dir\", $kind) \
               }}; \
               Write-Output 'added' }}; \
             $reg.Close()"
        );
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ])
            .output()
            .map_err(|e| format!("执行 PowerShell 失败：{e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("添加 PATH 失败：{stderr}"));
        }
        return Ok(match stdout.as_str() {
            "added" => "已添加到用户 PATH；新开的终端生效（已打开的终端与 ZCode 需重启）".into(),
            "exists" => "已在用户 PATH 中，无需重复添加".into(),
            other => format!("处理结果：{other}"),
        });
    }

    #[allow(unreachable_code)]
    Err("当前平台不支持自动添加 PATH，请手动配置".into())
}

/// 全局技能根目录：跨 Agent 通用的 `~/.agents/skills/` 约定
fn skill_global_root() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "无法确定用户主目录".to_string())?;
    Ok(home.join(".agents").join("skills"))
}

/// 按标准技能布局复制到目标根目录：`<根>/ashell-cli/SKILL.md`，返回最终路径
fn write_skill(root: &std::path::Path, app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let src = skill_source(app)?;
    let dest = root.join("ashell-cli").join("SKILL.md");
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
    }
    std::fs::copy(&src, &dest).map_err(|e| {
        format!(
            "复制失败（源 {} → 目标 {}）：{e}",
            src.display(),
            dest.display()
        )
    })?;
    log::info!("skill installed: {} → {}", src.display(), dest.display());
    Ok(dest)
}

/// 已安装到全局技能目录则返回路径
#[tauri::command]
pub async fn check_skill_installed() -> Result<Option<String>, String> {
    let dest = skill_global_root()?.join("ashell-cli").join("SKILL.md");
    Ok(dest.is_file().then(|| dest.to_string_lossy().into_owned()))
}

/// 安装到全局技能目录 `~/.agents/skills/ashell-cli/SKILL.md`
#[tauri::command]
pub async fn install_skill_global(app: tauri::AppHandle) -> Result<String, String> {
    let dest = write_skill(&skill_global_root()?, &app)?;
    Ok(dest.to_string_lossy().into_owned())
}

/// 安装到用户指定的目录（目录选择器选取）；按标准布局写入 `<目录>/ashell-cli/SKILL.md`
#[tauri::command]
pub async fn install_skill_to(app: tauri::AppHandle, dest_root: String) -> Result<String, String> {
    let dest = write_skill(std::path::Path::new(&dest_root), &app)?;
    Ok(dest.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::{asset_name, install_response, is_asset_redirect, release_url};

    #[test]
    fn release_sources_match_fork_and_current_version() {
        let fork = "https://github.com/pengwen135/ashell";
        let version = env!("CARGO_PKG_VERSION");
        assert!(asset_name().starts_with(&format!("ashell-cli_{version}_")));
        assert_eq!(
            release_url(),
            format!("{fork}/releases/download/v{version}/{}", asset_name())
        );
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(config["bundle"]["homepage"], fork);
        let updater = &config["plugins"]["updater"];
        assert_eq!(
            updater["endpoints"],
            serde_json::json!([format!("{fork}/releases/latest/download/latest.json")])
        );
        assert!(updater["pubkey"]
            .as_str()
            .is_some_and(|key| !key.is_empty()));
    }

    #[test]
    fn redirects_are_limited_to_https_asset_hosts() {
        for url in [
            "https://release-assets.githubusercontent.com/asset",
            "https://objects.githubusercontent.com/asset",
        ] {
            assert!(is_asset_redirect(&url.parse().unwrap()));
        }
        for url in [
            "https://github.com/other/ashell/releases/download/v1/asset",
            "http://release-assets.githubusercontent.com/asset",
            "https://objects.githubusercontent.com.example.com/asset",
            "https://objects.githubusercontent.com:8443/asset",
        ] {
            assert!(!is_asset_redirect(&url.parse().unwrap()));
        }
    }

    fn response(status: u16, body: &'static str) -> reqwest::Response {
        axum::http::Response::builder()
            .status(status)
            .body(body)
            .unwrap()
            .into()
    }

    #[tokio::test]
    async fn only_missing_releases_report_unavailable_and_errors_keep_existing_cli() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ashell-cli");
        std::fs::write(&path, b"old").unwrap();
        for status in [404, 410, 403, 429, 500, 302, 206, 200] {
            let body = if status == 200 { "" } else { "error body" };
            let err = install_response(response(status, body), || Ok(path.clone()), |_| {})
                .await
                .unwrap_err();
            assert_eq!(
                err == "CLI_RELEASE_UNAVAILABLE",
                matches!(status, 404 | 410)
            );
            assert!(!err.contains("error body"));
            assert_eq!(std::fs::read(&path).unwrap(), b"old");
        }
    }

    #[tokio::test]
    async fn complete_download_replaces_existing_cli() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ashell-cli");
        std::fs::write(&path, b"old").unwrap();
        let installed = install_response(response(200, "new"), || Ok(path.clone()), |_| {})
            .await
            .unwrap();
        assert_eq!(installed, path.to_string_lossy());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    /// macOS arm64 构建上，资产名应与本平台匹配且不含扩展名
    #[test]
    fn asset_name_matches_host_platform() {
        let name = asset_name();
        assert!(name.starts_with("ashell-cli_"));
        if cfg!(target_os = "macos") {
            assert!(name.contains("_macos_"));
            assert!(!name.ends_with(".exe"));
        } else if cfg!(target_os = "windows") {
            assert!(name.contains("_windows_"));
            assert!(name.ends_with(".exe"));
        }
        // 命名段来自白名单，绝不包含反斜杠等路径字符
        assert!(!name.contains('\\'));
    }
}
