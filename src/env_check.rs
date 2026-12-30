use crate::config::GlobalSettings;
use anyhow::{Context, Result, bail};
use std::fs;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[derive(Debug, Clone, Default)]
pub struct EnvStatus {
    pub jdk_ready: bool,
    pub jdk_path: Option<PathBuf>,
    pub jdk_version: String,
    pub keytool_path: Option<PathBuf>,

    pub sdk_ready: bool,
    pub sdk_path: Option<PathBuf>,
    pub platforms: Vec<String>,
    pub build_tools: Vec<String>,

    pub template_ready: bool,
    pub template_path: PathBuf,
}

impl EnvStatus {
    pub fn summary_text(&self) -> String {
        let jdk = if self.jdk_ready {
            format!("JDK: {}", self.jdk_version)
        } else {
            "JDK: 未就绪".to_string()
        };
        let sdk = if self.sdk_ready {
            let p = self
                .platforms
                .last()
                .cloned()
                .unwrap_or_else(|| "已就绪".to_string());
            format!("SDK: 已就绪 ({p})")
        } else {
            "SDK: 未就绪".to_string()
        };
        let tpl = if self.template_ready {
            "模板工程: 已就绪"
        } else {
            "模板工程: 未初始化"
        };
        format!("{jdk}  |  {sdk}  |  {tpl}")
    }
}

pub fn detect_environment(global: &GlobalSettings) -> EnvStatus {
    let mut status = EnvStatus::default();

    // 1. 检测 JDK
    let jdk_candidate = find_jdk(&global.jdk_path);
    if let Some(jdk_dir) = jdk_candidate {
        let java_exe = jdk_dir.join("bin").join("java.exe");
        let keytool_exe = jdk_dir.join("bin").join("keytool.exe");
        if java_exe.exists() {
            status.jdk_ready = true;
            status.jdk_version = read_java_version(&java_exe).unwrap_or_else(|| "已就绪".to_string());
            status.jdk_path = Some(jdk_dir);
            if keytool_exe.exists() {
                status.keytool_path = Some(keytool_exe);
            }
        }
    }

    // 2. 检测 Android SDK
    let sdk_candidate = find_android_sdk(&global.android_sdk_path);
    if let Some(sdk_dir) = sdk_candidate {
        let platforms = list_subdirs(&sdk_dir.join("platforms"));
        let build_tools = list_subdirs(&sdk_dir.join("build-tools"));
        status.sdk_ready = !platforms.is_empty() || sdk_dir.join("platform-tools").exists();
        status.sdk_path = Some(sdk_dir);
        status.platforms = platforms;
        status.build_tools = build_tools;
    }

    // 3. 检测内置模板工程
    let tpl_dir = PathBuf::from(global.template_project_path.trim());
    status.template_ready = is_valid_android_template(&tpl_dir);
    status.template_path = tpl_dir;

    status
}

fn find_jdk(custom: &str) -> Option<PathBuf> {
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.join("bin").join("java.exe").exists() {
            return Some(p);
        }
    }

    if let Ok(java_home) = std::env::var("JAVA_HOME") {
        let p = PathBuf::from(java_home.trim());
        if p.join("bin").join("java.exe").exists() {
            return Some(p);
        }
    }

    // 通过 where java 推导
    if let Ok(out) = hidden_command("where.exe").arg("java").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let p = PathBuf::from(line.trim());
                if let Some(home) = p.parent().and_then(|b| b.parent()) {
                    if home.join("bin").join("javac.exe").exists()
                        || home.join("bin").join("keytool.exe").exists()
                    {
                        return Some(home.to_path_buf());
                    }
                }
            }
        }
    }

    // 常见安装路径扫描
    let common_roots = [
        r"D:\Android",
        r"C:\Program Files\Java",
        r"C:\Program Files\Eclipse Adoptium",
        r"C:\Program Files\Microsoft",
        r"C:\Program Files\Android\Android Studio\jbr",
    ];
    for root in common_roots {
        let rp = Path::new(root);
        if rp.join("bin").join("java.exe").exists() {
            return Some(rp.to_path_buf());
        }
        if let Ok(entries) = fs::read_dir(rp) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && p.join("bin").join("java.exe").exists() {
                    return Some(p);
                }
            }
        }
    }

    None
}

fn find_android_sdk(custom: &str) -> Option<PathBuf> {
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.exists() {
            return Some(p);
        }
    }

    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(val) = std::env::var(env_key) {
            let p = PathBuf::from(val.trim());
            if p.exists() {
                return Some(p);
            }
        }
    }

    let mut candidates = vec![
        PathBuf::from(r"D:\Android\Sdk"),
        PathBuf::from(r"C:\Android\Sdk"),
    ];
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app_data).join("Android").join("Sdk"));
    }

    for c in candidates {
        if c.join("platforms").exists() || c.join("platform-tools").exists() {
            return Some(c);
        }
    }
    None
}

fn read_java_version(java_exe: &Path) -> Option<String> {
    let out = hidden_command(java_exe).arg("-version").output().ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for line in combined.lines() {
        if let Some(start) = line.find('"') {
            if let Some(end) = line[start + 1..].find('"') {
                let ver = &line[start + 1..start + 1 + end];
                let short = ver.split('.').take(2).collect::<Vec<_>>().join(".");
                return Some(short);
            }
        }
    }
    None
}

fn list_subdirs(dir: &Path) -> Vec<String> {
    let mut items = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    items.push(name.to_string());
                }
            }
        }
    }
    items.sort();
    items
}

pub fn is_valid_android_template(dir: &Path) -> bool {
    if !dir.exists() {
        return false;
    }
    let has_gradle = dir.join("gradlew.bat").exists() || dir.join("build.gradle").exists();
    let has_app = dir.join("app").join("build.gradle").exists()
        || dir.join("simpleDemo").join("build.gradle").exists();
    has_gradle && has_app
}

/// 查找模板工程中的 Android App 模块目录（支持标准 `app` 或 DCloud 默认 `simpleDemo`）
pub fn find_app_module_dir(template_dir: &Path) -> Option<PathBuf> {
    for name in ["app", "simpleDemo"] {
        let p = template_dir.join(name);
        if p.join("build.gradle").exists() {
            return Some(p);
        }
    }
    None
}

/// 从 DCloud 官方离线 SDK（支持已解压目录，也支持直接传入 .zip 压缩包）自动初始化内置模板工程
pub fn init_template_from_offline_sdk(
    offline_sdk_input: &Path,
    target_template_dir: &Path,
    sdk_path: Option<&Path>,
    mut log: impl FnMut(String),
) -> Result<()> {
    if offline_sdk_input.as_os_str().is_empty() {
        bail!("请先选择 DCloud Android 离线 SDK 目录或 .zip 压缩包（若尚未下载，可点击「下载离线 SDK」前往官网下载）");
    }
    if !offline_sdk_input.exists() {
        bail!("离线 SDK 路径不存在: {}", offline_sdk_input.display());
    }

    let extracted_root: PathBuf;
    let offline_sdk_dir: &Path = if offline_sdk_input.is_file()
        && offline_sdk_input
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        extracted_root = target_template_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("offline-sdk-extracted");
        if extracted_root.exists() {
            let _ = fs::remove_dir_all(&extracted_root);
        }
        fs::create_dir_all(&extracted_root)?;
        log(format!(
            "检测到离线 SDK 压缩包，正在自动解压（约需 10-30 秒）: {}",
            offline_sdk_input.display()
        ));
        let zip_str = offline_sdk_input.to_string_lossy().replace('\'', "''");
        let dst_str = extracted_root.to_string_lossy().replace('\'', "''");
        let out = hidden_command("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Expand-Archive -LiteralPath '{zip_str}' -DestinationPath '{dst_str}' -Force"
                ),
            ])
            .output()
            .context("调用 PowerShell 解压离线 SDK 失败")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            bail!("解压离线 SDK 压缩包失败: {err}");
        }
        log("压缩包解压完成，正在识别模板工程...".to_string());
        &extracted_root
    } else {
        offline_sdk_input
    };

    log(format!(
        "正在扫描离线 SDK 目录: {}",
        offline_sdk_dir.display()
    ));

    // 自动寻找 HBuilder-Integrate-AS 工程目录
    let source_project = find_hbuilder_template_in_sdk(offline_sdk_dir).with_context(|| {
        "未在所选目录中找到 HBuilder-Integrate-AS 或含 build.gradle 的离线工程模板，请确认选择的是 DCloud Android 离线 SDK 解压目录"
    })?;

    log(format!(
        "已识别官方模板工程: {}",
        source_project.display()
    ));

    if target_template_dir.exists() {
        log("清理旧的内置模板目录...".to_string());
        fs::remove_dir_all(target_template_dir).with_context(|| {
            format!("无法清理旧模板目录: {}", target_template_dir.display())
        })?;
    }
    fs::create_dir_all(target_template_dir)?;

    log(format!(
        "正在复制模板工程到内置工作区: {}",
        target_template_dir.display()
    ));
    copy_dir_recursive(&source_project, target_template_dir)?;

    // 若离线 SDK 根目录有 SDK/libs 下的 .aar / .jar，检查是否需要补全到模板模块 libs/
    if let Some(app_module) = find_app_module_dir(target_template_dir) {
        let target_libs = app_module.join("libs");
        let sdk_libs = find_sdk_libs_dir(offline_sdk_dir);
        if let Some(src_libs) = sdk_libs {
            let need_copy = !target_libs.exists()
                || fs::read_dir(&target_libs)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(true);
            if need_copy {
                fs::create_dir_all(&target_libs)?;
                let mut copied = 0usize;
                for entry in fs::read_dir(&src_libs)? {
                    let entry = entry?;
                    let p = entry.path();
                    if p.is_file() {
                        if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
                            let ext = ext.to_ascii_lowercase();
                            if ext == "aar" || ext == "jar" {
                                let name = entry.file_name();
                                let dest = target_libs.join(&name);
                                if !dest.exists() {
                                    fs::copy(&p, &dest)?;
                                    copied += 1;
                                }
                            }
                        }
                    }
                }
                if copied > 0 {
                    log(format!("已自动补全 {copied} 个离线 SDK 依赖库 (.aar/.jar)"));
                }
            }
        }
    }

    // 写入 local.properties
    if let Some(sdk) = sdk_path {
        write_local_properties(target_template_dir, sdk)?;
        log(format!("已自动生成 local.properties (sdk.dir={})", sdk.display()));
    }

    log("内置 Android 模板工程初始化完成！以后日常打包无需再配置工程目录。".to_string());
    Ok(())
}

pub fn write_local_properties(template_dir: &Path, sdk_path: &Path) -> Result<()> {
    let escaped = sdk_path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace(':', "\\:");
    let content = format!(
        "# Auto-generated by hbx-apk-packer\nsdk.dir={escaped}\n"
    );
    fs::write(template_dir.join("local.properties"), content)?;
    Ok(())
}

fn find_hbuilder_template_in_sdk(root: &Path) -> Option<PathBuf> {
    if is_valid_android_template(root) {
        return Some(root.to_path_buf());
    }
    let direct_names = ["HBuilder-Integrate-AS", "HBuilder-HelloUniApp"];
    for name in direct_names {
        let p = root.join(name);
        if is_valid_android_template(&p) {
            return Some(p);
        }
    }
    // 最多向下查找 3 层
    for entry in WalkDir::new(root).max_depth(3).into_iter().flatten() {
        let p = entry.path();
        if p.is_dir() && is_valid_android_template(p) {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn find_sdk_libs_dir(root: &Path) -> Option<PathBuf> {
    let candidates = [root.join("SDK").join("libs"), root.join("libs")];
    for c in candidates {
        if c.exists() && c.is_dir() {
            return Some(c);
        }
    }
    None
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in WalkDir::new(src).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        let rel = path.strip_prefix(src)?;
        // 跳过无关构建缓存目录
        if rel.components().any(|c| {
            matches!(
                c.as_os_str().to_str(),
                Some(".gradle") | Some("build") | Some(".idea") | Some(".git")
            )
        }) {
            continue;
        }
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(path, &target)?;
        }
    }
    Ok(())
}
