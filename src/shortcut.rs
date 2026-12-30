use crate::config::AppConfig;

/// 首次运行时在当前用户桌面创建指向本程序的快捷方式（.lnk）。
/// - 仅在 Windows 且非 `target/debug` / `target/release` 开发构建目录下触发。
/// - 创建成功后写入 `config.desktop_shortcut_created = true`，后续启动不再重复创建。
pub fn ensure_desktop_shortcut_on_first_run(config: &mut AppConfig) -> Option<String> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = config;
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        if config.desktop_shortcut_created {
            return None;
        }

        let exe_path = std::env::current_exe().ok()?;
        let parent = exe_path.parent()?;

        // 开发调试目录（target/debug 或 target/release）不创建桌面快捷方式
        let is_target_dir = parent
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n == "debug" || n == "release")
            && parent
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .is_some_and(|n| n == "target");
        if is_target_dir {
            return None;
        }

        let link_name = match exe_path.file_stem().and_then(|s| s.to_str()) {
            Some(stem) if !stem.is_empty() && !stem.eq_ignore_ascii_case("hbx-apk-packer") => {
                stem.to_string()
            }
            _ => "HBuilderX本地打包工具".to_string(),
        };

        // CREATE_NO_WINDOW: 静默调用 PowerShell 创建快捷方式，不闪黑框
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = r#"
$ErrorActionPreference = 'Stop'
$desktop = [Environment]::GetFolderPath('Desktop')
if ([string]::IsNullOrWhiteSpace($desktop)) { exit 1 }
$lnkPath = Join-Path $desktop ($env:HBX_LNK_NAME + '.lnk')
$ws = New-Object -ComObject WScript.Shell
$sc = $ws.CreateShortcut($lnkPath)
$sc.TargetPath = $env:HBX_EXE_PATH
$sc.WorkingDirectory = $env:HBX_WORK_DIR
$sc.IconLocation = "$($env:HBX_EXE_PATH),0"
$sc.Description = 'HBuilderX 极简本地打包工具'
$sc.Save()
Write-Output $lnkPath
"#;

        let output = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .env("HBX_EXE_PATH", exe_path.as_os_str())
            .env("HBX_WORK_DIR", parent.as_os_str())
            .env("HBX_LNK_NAME", &link_name)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;

        if output.status.success() {
            config.desktop_shortcut_created = true;
            let _ = config.save();
            let created = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if created.is_empty() {
                Some(format!("首次运行已在桌面创建快捷方式: {link_name}.lnk"))
            } else {
                Some(format!("首次运行已在桌面创建快捷方式: {created}"))
            }
        } else {
            None
        }
    }
}
