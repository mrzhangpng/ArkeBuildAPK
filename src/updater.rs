//! 在线检查更新、下载新版本并执行自替换重启（基于 GitHub Releases）
//!
//! 为保持零额外依赖与极速编译，网络请求复用系统自带的 `curl`（Windows 10/11 原生内置）。

use crate::changelog::APP_VERSION;
use crate::env_check::hidden_command;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

pub const GITHUB_OWNER: &str = "mrzhangpng";
pub const GITHUB_REPO: &str = "ArkeBuildAPK";

#[derive(Debug, Clone)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct RemoteRelease {
    pub version: String,
    pub title: String,
    pub body: String,
    pub published_at: String,
    pub html_url: String,
    pub exe_asset: Option<ReleaseAsset>,
}

#[derive(Debug, Clone)]
pub enum UpdateCheckResult {
    UpToDate { note: String },
    UpdateAvailable(RemoteRelease),
}

#[derive(Debug, Clone)]
pub enum UpdateEvent {
    CheckDone(std::result::Result<UpdateCheckResult, String>),
    DownloadProgress {
        downloaded: u64,
        total: u64,
    },
    DownloadFinished(std::result::Result<PathBuf, String>),
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn curl_bin() -> &'static str {
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

pub fn normalize_version(v: &str) -> &str {
    v.trim().trim_start_matches(['v', 'V'])
}

/// 比较两个语义化版本号，若 `remote > current` 返回 `true`
pub fn is_newer_version(remote: &str, current: &str) -> bool {
    let parse_nums = |s: &str| -> Vec<u64> {
        normalize_version(s)
            .split(['-', '+'])
            .next()
            .unwrap_or("")
            .split('.')
            .map(|p| p.trim().parse::<u64>().unwrap_or(0))
            .collect()
    };

    let r = parse_nums(remote);
    let c = parse_nums(current);
    let max_len = r.len().max(c.len());
    for i in 0..max_len {
        let rv = *r.get(i).unwrap_or(&0);
        let cv = *c.get(i).unwrap_or(&0);
        if rv != cv {
            return rv > cv;
        }
    }
    false
}

/// 查询 GitHub Releases 最新版本信息
pub fn check_latest_release() -> Result<UpdateCheckResult> {
    let api_url = format!(
        "https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
    );
    let ua = format!("hbx-apk-packer/{APP_VERSION}");

    let output = hidden_command(curl_bin())
        .args([
            "-sS",
            "-L",
            "--max-time",
            "15",
            "-w",
            "\n%{http_code}",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {ua}"),
            &api_url,
        ])
        .output()
        .context("无法调用 curl 检查更新（请确认系统已安装 curl）")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "网络请求失败{}",
            if stderr.is_empty() {
                String::new()
            } else {
                format!("：{stderr}")
            }
        );
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let (body, status_line) = raw
        .rsplit_once('\n')
        .unwrap_or((raw.as_ref(), "0"));
    let status_code: u16 = status_line.trim().parse().unwrap_or(0);

    if status_code == 404 {
        return Ok(UpdateCheckResult::UpToDate {
            note: "当前已是最新版本（GitHub 仓库尚未发布 Release）".to_string(),
        });
    }
    if !(200..300).contains(&status_code) {
        bail!("GitHub API 返回异常状态码：HTTP {status_code}");
    }

    let gh: GhRelease = serde_json::from_str(body)
        .context("解析 GitHub Release 响应失败")?;

    let remote_ver = normalize_version(&gh.tag_name).to_string();
    if !is_newer_version(&remote_ver, APP_VERSION) {
        return Ok(UpdateCheckResult::UpToDate {
            note: format!("当前已是最新版本 v{APP_VERSION}"),
        });
    }

    let exe_asset = gh
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
        .map(|a| ReleaseAsset {
            name: a.name.clone(),
            download_url: a.browser_download_url.clone(),
            size: a.size,
        });

    let published_at = gh
        .published_at
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(10)
        .collect::<String>();

    Ok(UpdateCheckResult::UpdateAvailable(RemoteRelease {
        version: remote_ver,
        title: gh.name.unwrap_or_default(),
        body: gh.body.unwrap_or_default(),
        published_at,
        html_url: gh.html_url,
        exe_asset,
    }))
}

/// 下载指定 Release 资产到临时目录，并周期性上报下载字节进度
pub fn download_release_asset(asset: &ReleaseAsset, tx: &Sender<UpdateEvent>) -> Result<PathBuf> {
    let update_dir = std::env::temp_dir().join("hbx-apk-packer-update");
    fs::create_dir_all(&update_dir)
        .with_context(|| format!("创建更新临时目录失败：{}", update_dir.display()))?;

    let safe_name = asset
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let target_path = update_dir.join(if safe_name.is_empty() {
        "update.exe".to_string()
    } else {
        safe_name
    });
    let part_path = target_path.with_extension("exe.part");
    let _ = fs::remove_file(&part_path);

    let ua = format!("hbx-apk-packer/{APP_VERSION}");
    let mut child = hidden_command(curl_bin())
        .args([
            "-sS",
            "-L",
            "--fail",
            "--retry",
            "2",
            "--max-time",
            "300",
            "-H",
            &format!("User-Agent: {ua}"),
            "-o",
            &part_path.to_string_lossy(),
            &asset.download_url,
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("启动 curl 下载更新包失败")?;

    let total = asset.size;
    loop {
        let downloaded = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let _ = tx.send(UpdateEvent::DownloadProgress { downloaded, total });

        if let Some(status) = child.try_wait().context("等待下载进程失败")? {
            if !status.success() {
                let mut err_buf = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut err_buf);
                }
                let _ = fs::remove_file(&part_path);
                let detail = err_buf.trim();
                bail!(
                    "下载更新包失败{}",
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!("：{detail}")
                    }
                );
            }
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }

    let final_len = fs::metadata(&part_path)
        .map(|m| m.len())
        .context("读取已下载更新包大小失败")?;
    if final_len == 0 {
        let _ = fs::remove_file(&part_path);
        bail!("下载的更新包为空文件");
    }
    if total > 0 && final_len != total {
        let _ = fs::remove_file(&part_path);
        bail!("更新包大小校验不匹配（预期 {total} 字节，实际 {final_len} 字节）");
    }

    let _ = fs::remove_file(&target_path);
    fs::rename(&part_path, &target_path).with_context(|| {
        format!(
            "重命名临时更新包失败：{} -> {}",
            part_path.display(),
            target_path.display()
        )
    })?;

    let _ = tx.send(UpdateEvent::DownloadProgress {
        downloaded: final_len,
        total: final_len,
    });

    Ok(target_path)
}

/// 生成隐藏更新脚本：等待当前进程退出 → 覆盖当前 exe → 启动新版本 → 自动删除脚本
#[cfg(windows)]
pub fn apply_update_and_restart(downloaded_exe: &Path) -> Result<()> {
    let current_exe = std::env::current_exe().context("获取当前程序路径失败")?;
    let script_path = std::env::temp_dir()
        .join("hbx-apk-packer-update")
        .join("apply-update.cmd");

    let src = downloaded_exe.to_string_lossy().replace('%', "%%");
    let dst = current_exe.to_string_lossy().replace('%', "%%");
    let work_dir = current_exe
        .parent()
        .map(|p| p.to_string_lossy().replace('%', "%%"))
        .unwrap_or_default();

    // 最多等待/重试 30 次（约 15 秒），确保旧进程完全退出并释放 exe 文件锁
    let script = format!(
        "@echo off\r\n\
chcp 65001 >nul\r\n\
set \"SRC={src}\"\r\n\
set \"DST={dst}\"\r\n\
set \"DIR={work_dir}\"\r\n\
set /a COUNT=0\r\n\
:retry\r\n\
ping -n 1 -w 500 127.0.0.1 >nul\r\n\
copy /Y \"%SRC%\" \"%DST%\" >nul 2>&1\r\n\
if %ERRORLEVEL% EQU 0 goto done\r\n\
set /a COUNT+=1\r\n\
if %COUNT% LSS 30 goto retry\r\n\
echo 更新失败：无法覆盖主程序文件。> \"%DIR%\\update-error.log\"\r\n\
exit /b 1\r\n\
:done\r\n\
del /F /Q \"%SRC%\" >nul 2>&1\r\n\
start \"\" /D \"%DIR%\" \"%DST%\"\r\n\
del /F /Q \"%~f0\" >nul 2>&1\r\n"
    );

    // Windows cmd /C 处理 UTF-8 路径，写入无 BOM UTF-8
    fs::write(&script_path, script.as_bytes())
        .with_context(|| format!("写入更新脚本失败：{}", script_path.display()))?;

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    std::process::Command::new("cmd.exe")
        .args(["/C", &script_path.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()
        .context("启动自更新替换脚本失败")?;

    Ok(())
}

#[cfg(not(windows))]
pub fn apply_update_and_restart(downloaded_exe: &Path) -> Result<()> {
    let current_exe = std::env::current_exe().context("获取当前程序路径失败")?;
    let mut perms = fs::metadata(downloaded_exe)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o755);
        fs::set_permissions(downloaded_exe, perms)?;
    }
    fs::rename(downloaded_exe, &current_exe)
        .or_else(|_| fs::copy(downloaded_exe, &current_exe).map(|_| ()))
        .context("替换主程序失败")?;
    let _ = std::process::Command::new(&current_exe).spawn();
    Ok(())
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.0} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 将 GitHub Release 的 Markdown 正文按行切分为简洁条目，便于弹窗卡片展示
pub fn parse_release_body_lines(body: &str) -> Vec<String> {
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            l.trim_start_matches('#')
                .trim_start_matches('-')
                .trim_start_matches('*')
                .trim()
                .to_string()
        })
        .filter(|l| !l.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_newer_version() {
        assert!(is_newer_version("0.2.0", "0.1.0"));
        assert!(is_newer_version("v0.1.1", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("v0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.0.9", "0.1.0"));
    }
}
