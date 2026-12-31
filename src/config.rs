use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CertMode {
    #[default]
    CustomKeystore,
    PublicTest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PackageType {
    #[default]
    Release,
    Debug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ResourceSourceMode {
    /// 打包前自动执行前端源码构建（pnpm build:app 等）
    #[default]
    BuildFromSource,
    /// 直接复用项目已有的 dist/build/app 或 unpackage/resources 资源
    ReuseExisting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AbiPreset {
    /// 仅 64 位真机 (arm64-v8a，体积最小)
    Arm64Only,
    /// 真机双架构 (arm64-v8a + armeabi-v7a，推荐)
    #[default]
    RealDeviceDual,
    /// 全架构 (含模拟器 x86/x86_64，体积最大)
    AllWithEmulator,
}

impl AbiPreset {
    pub const ALL: [Self; 3] = [
        Self::Arm64Only,
        Self::RealDeviceDual,
        Self::AllWithEmulator,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Arm64Only => "仅 64 位真机 (arm64-v8a，体积最小)",
            Self::RealDeviceDual => "真机双架构 (arm64-v8a + armeabi-v7a，推荐)",
            Self::AllWithEmulator => "全架构 (含模拟器 x86/x86_64，体积最大)",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Arm64Only => 0,
            Self::RealDeviceDual => 1,
            Self::AllWithEmulator => 2,
        }
    }

    pub fn from_label(label: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|p| p.label() == label)
            .unwrap_or_default()
    }

    pub fn abi_list(self) -> &'static [&'static str] {
        match self {
            Self::Arm64Only => &["arm64-v8a"],
            Self::RealDeviceDual => &["arm64-v8a", "armeabi-v7a"],
            Self::AllWithEmulator => &["arm64-v8a", "armeabi-v7a", "x86", "x86_64"],
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ManifestInfo {
    pub found: bool,
    pub manifest_path: Option<PathBuf>,
    pub manifest_ts_path: Option<PathBuf>,
    pub app_name: String,
    pub app_id: String,
    pub version_name: String,
    pub version_code: String,
    pub default_package_name: String,
    /// (density, absolute_path) 例如 ("xxhdpi", ".../144x144.png")
    pub android_icons: Vec<(String, PathBuf)>,
    /// 最高分辨率项目图标（优先 1024x1024 / xxxhdpi，用于自动生成通用开屏图）
    pub best_icon_path: Option<PathBuf>,
    /// manifest.json 中显式配置的 Android 开屏图（若有）
    pub android_splash: Option<PathBuf>,
    pub has_existing_dist: bool,
}

impl ManifestInfo {
    pub fn load_from_project(project_dir: &Path) -> Self {
        let mut info = Self::default();
        if !project_dir.exists() {
            return info;
        }

        // 1. 先检查 unibest 的 manifest.config.ts / manifest.config.js（版本号真源）
        for ts_name in ["manifest.config.ts", "manifest.config.js"] {
            let p = project_dir.join(ts_name);
            if p.exists() {
                info.manifest_ts_path = Some(p);
                break;
            }
        }

        // 2. 读取 src/manifest.json 或 manifest.json
        let candidates = [
            project_dir.join("src").join("manifest.json"),
            project_dir.join("manifest.json"),
        ];
        if let Some(manifest_path) = candidates.into_iter().find(|p| p.exists()) {
            if let Ok(raw) = fs::read_to_string(&manifest_path) {
                let cleaned = strip_json_comments(&raw);
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&cleaned) {
                    info.found = true;
                    info.manifest_path = Some(manifest_path);
                    info.app_name = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    info.app_id = val
                        .get("appid")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    info.version_name = val
                        .get("versionName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("1.0.0")
                        .to_string();
                    info.version_code = match val.get("versionCode") {
                        Some(serde_json::Value::String(s)) => s.clone(),
                        Some(serde_json::Value::Number(n)) => n.to_string(),
                        _ => "100".to_string(),
                    };

                    if let Some(icons) = val
                        .pointer("/app-plus/distribute/icons/android")
                        .and_then(|v| v.as_object())
                    {
                        for (density, rel) in icons {
                            if let Some(rel_str) = rel.as_str() {
                                let abs = project_dir.join(rel_str.replace('/', "\\"));
                                if abs.exists() {
                                    info.android_icons.push((density.clone(), abs));
                                }
                            }
                        }
                    }

                    // 优先挑选最高清图标（appstore 1024x1024 -> xxxhdpi -> xxhdpi -> ...），确保自动生成的开屏图标清晰不糊
                    if let Some(appstore_rel) = val
                        .pointer("/app-plus/distribute/icons/ios/appstore")
                        .and_then(|v| v.as_str())
                    {
                        let abs = project_dir.join(appstore_rel.replace('/', "\\"));
                        if abs.exists() {
                            info.best_icon_path = Some(abs);
                        }
                    }
                    if info.best_icon_path.is_none() {
                        for pref in ["xxxhdpi", "xxhdpi", "xhdpi", "hdpi", "mdpi"] {
                            if let Some((_, p)) = info
                                .android_icons
                                .iter()
                                .find(|(d, _)| d.eq_ignore_ascii_case(pref))
                            {
                                info.best_icon_path = Some(p.clone());
                                break;
                            }
                        }
                    }
                    if info.best_icon_path.is_none() {
                        if let Some((_, p)) = info.android_icons.first() {
                            info.best_icon_path = Some(p.clone());
                        }
                    }

                    // 读取 manifest.json 中配置的 Android 自定义开屏启动图（若有）
                    if let Some(splash_val) = val
                        .pointer("/app-plus/distribute/splashScreens/android")
                        .or_else(|| val.pointer("/app-plus/distribute/android/splash"))
                    {
                        let rel_opt = if let Some(s) = splash_val.as_str() {
                            Some(s.to_string())
                        } else if let Some(obj) = splash_val.as_object() {
                            ["xxhdpi", "xhdpi", "hdpi", "mdpi", "default"]
                                .iter()
                                .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
                                .map(|s| s.to_string())
                        } else {
                            None
                        };
                        if let Some(rel_str) = rel_opt {
                            let abs = project_dir.join(rel_str.replace('/', "\\"));
                            if abs.exists() {
                                info.android_splash = Some(abs);
                            }
                        }
                    }
                }
            }
        }

        // 3. 若存在 manifest.config.ts，以其中的 versionName / versionCode 为准
        if let Some(ts_path) = &info.manifest_ts_path {
            if let Ok(ts_raw) = fs::read_to_string(ts_path) {
                info.found = true;
                if let Some(vn) = extract_ts_field(&ts_raw, "versionName") {
                    info.version_name = vn;
                }
                if let Some(vc) = extract_ts_field(&ts_raw, "versionCode") {
                    info.version_code = vc;
                }
            }
        }

        if !info.app_id.is_empty() {
            let suffix = info.app_id.trim_start_matches("__UNI__");
            info.default_package_name = format!("uni.UNI{suffix}");
        }

        info.has_existing_dist = project_dir
            .join("dist")
            .join("build")
            .join("app")
            .join("manifest.json")
            .exists()
            || project_dir.join("unpackage").join("resources").exists();

        info
    }

    /// 将版本号同步回写到项目的 manifest.config.ts（若存在）与 manifest.json
    pub fn write_version_to_project(
        project_dir: &Path,
        version_name: &str,
        version_code: &str,
    ) -> Result<Vec<String>> {
        let mut updated_files = Vec::new();
        let vn = version_name.trim();
        let vc = version_code.trim();
        if vn.is_empty() && vc.is_empty() {
            return Ok(updated_files);
        }

        for ts_name in ["manifest.config.ts", "manifest.config.js"] {
            let p = project_dir.join(ts_name);
            if p.exists() {
                let mut content = fs::read_to_string(&p)?;
                let mut changed = false;
                if !vn.is_empty() {
                    if let Some(next) = replace_ts_field(&content, "versionName", vn) {
                        if next != content {
                            content = next;
                            changed = true;
                        }
                    }
                }
                if !vc.is_empty() {
                    if let Some(next) = replace_ts_field(&content, "versionCode", vc) {
                        if next != content {
                            content = next;
                            changed = true;
                        }
                    }
                }
                if changed {
                    fs::write(&p, content)?;
                    updated_files.push(ts_name.to_string());
                }
            }
        }

        for json_rel in ["src\\manifest.json", "manifest.json"] {
            let p = project_dir.join(json_rel);
            if p.exists() {
                let mut content = fs::read_to_string(&p)?;
                let mut changed = false;
                if !vn.is_empty() {
                    if let Some(next) = replace_ts_field(&content, "versionName", vn) {
                        if next != content {
                            content = next;
                            changed = true;
                        }
                    }
                }
                if !vc.is_empty() {
                    if let Some(next) = replace_ts_field(&content, "versionCode", vc) {
                        if next != content {
                            content = next;
                            changed = true;
                        }
                    }
                }
                if changed {
                    fs::write(&p, content)?;
                    updated_files.push(json_rel.to_string());
                }
            }
        }

        Ok(updated_files)
    }

    pub fn summary_badge(&self) -> String {
        if !self.found {
            return "未识别到 manifest 配置（可选择 uni-app 项目目录）".to_string();
        }
        let ver_src = if self.manifest_ts_path.is_some() {
            "manifest.config.ts"
        } else {
            "manifest.json"
        };
        let icon_tip = if self.android_icons.is_empty() {
            "未配图标"
        } else {
            "已读取项目图标"
        };
        let dist_tip = if self.has_existing_dist {
            "已有构建产物"
        } else {
            "需编译源码"
        };
        format!(
            "{}  |  {}  |  v{} ({} · 来源:{})  |  {}  |  {}",
            self.app_name,
            self.app_id,
            self.version_name,
            self.version_code,
            ver_src,
            icon_tip,
            dist_tip
        )
    }
}

fn extract_ts_field(content: &str, key: &str) -> Option<String> {
    let pattern = format!(r#"['"]?{key}['"]?\s*:\s*(?:['"]([^'"]+)['"]|(\d+))"#);
    let re = regex::Regex::new(&pattern).ok()?;
    let caps = re.captures(content)?;
    caps.get(1)
        .or_else(|| caps.get(2))
        .map(|m| m.as_str().to_string())
}

fn replace_ts_field(content: &str, key: &str, new_val: &str) -> Option<String> {
    // 优先匹配带引号的字符串值：'versionName': '6.7.0' 或 "versionName": "6.7.0"
    let pat_str = format!(r#"(['"]?{key}['"]?\s*:\s*['"])([^'"]*)(['"])"#);
    let re_str = regex::Regex::new(&pat_str).ok()?;
    if re_str.is_match(content) {
        return Some(
            re_str
                .replace(content, format!("${{1}}{new_val}${{3}}"))
                .into_owned(),
        );
    }
    // 兜底匹配纯数字值：versionCode: 670
    let pat_num = format!(r#"(['"]?{key}['"]?\s*:\s*)(\d+)"#);
    let re_num = regex::Regex::new(&pat_num).ok()?;
    if re_num.is_match(content) {
        return Some(
            re_num
                .replace(content, format!("${{1}}{new_val}"))
                .into_owned(),
        );
    }
    None
}

/// 兼容 HBuilderX manifest.json 里可能带的 // 或 /* */ 注释
pub(crate) fn strip_json_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_str = false;
    let mut escaped = false;

    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalSettings {
    /// 可选：手动指定的 JDK 根目录（留空则自动检测）
    pub jdk_path: String,
    /// 可选：手动指定的 Android SDK 根目录（留空则自动检测）
    pub android_sdk_path: String,
    /// DCloud 官方 Android 离线 SDK 解压目录（仅初始化模板时需要）
    pub offline_sdk_path: String,
    /// 内置 Android 模板工程目录（默认 ./workspace/android-template）
    pub template_project_path: String,
    /// APK 输出目录（默认 ./output）
    pub output_dir: String,
}

impl Default for GlobalSettings {
    fn default() -> Self {
        let base = app_base_dir();
        Self {
            jdk_path: String::new(),
            android_sdk_path: String::new(),
            offline_sdk_path: String::new(),
            template_project_path: base
                .join("workspace")
                .join("android-template")
                .to_string_lossy()
                .to_string(),
            output_dir: base.join("output").to_string_lossy().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SigningConfig {
    pub cert_mode: CertMode,
    pub keystore_path: String,
    pub store_password: String,
    pub key_alias: String,
    /// 留空则默认与 store_password 一致
    pub key_password: String,
}

impl Default for SigningConfig {
    fn default() -> Self {
        Self {
            cert_mode: CertMode::CustomKeystore,
            keystore_path: String::new(),
            store_password: String::new(),
            key_alias: String::new(),
            key_password: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectProfile {
    pub name: String,
    /// uni-app / unibest 项目目录（自动读取 manifest.json）
    pub project_dir: String,
    /// Android 包名 (如 uni.UNI3042F00)
    pub package_name: String,
    /// DCloud 离线打包 AppKey
    pub dcloud_appkey: String,
    /// 打包类型：打正式包 / 打调试测试包
    pub package_type: PackageType,
    /// 前端资源来源：自动编译源码 / 直接复用已有 dist 资源
    pub resource_source_mode: ResourceSourceMode,
    /// CPU 架构过滤 (abiFilters)
    pub abi_preset: AbiPreset,
    /// 签名证书配置
    pub signing: SigningConfig,

    // ===== 以下为高级覆盖项（留空全部自动使用 manifest.json 中的配置） =====
    /// 手动指定前端打包资源目录（留空自动从项目 dist/build/app 或 unpackage/resources 获取）
    pub custom_resource_dir: String,
    /// 自定义前端构建命令（留空自动检测 pnpm build:app）
    pub frontend_build_cmd: String,
    /// 覆盖应用名称（留空用 manifest.json 的 name）
    pub override_app_name: String,
    /// 覆盖版本名称（留空用 manifest.json 的 versionName）
    pub override_version_name: String,
    /// 覆盖版本号（留空用 manifest.json 的 versionCode）
    pub override_version_code: String,
    /// 覆盖应用图标（留空自动用 manifest.json 配置的图标）
    pub override_icon_path: String,
    /// 覆盖开屏启动图（留空优先用 manifest.json 开屏图，否则自动生成白底+图标/名称通用开屏图）
    pub override_splash_path: String,
}

impl Default for ProjectProfile {
    fn default() -> Self {
        Self {
            name: "默认项目".to_string(),
            project_dir: String::new(),
            package_name: String::new(),
            dcloud_appkey: String::new(),
            package_type: PackageType::Release,
            resource_source_mode: ResourceSourceMode::BuildFromSource,
            abi_preset: AbiPreset::RealDeviceDual,
            signing: SigningConfig::default(),
            custom_resource_dir: String::new(),
            frontend_build_cmd: String::new(),
            override_app_name: String::new(),
            override_version_name: String::new(),
            override_version_code: String::new(),
            override_icon_path: String::new(),
            override_splash_path: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub global: GlobalSettings,
    pub active_profile_index: usize,
    pub profiles: Vec<ProjectProfile>,
    /// 首次运行时是否已在桌面创建快捷方式
    pub desktop_shortcut_created: bool,
    /// 已看过的更新内容版本号（与当前版本不一致时启动自动弹出）
    pub last_seen_changelog_version: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            global: GlobalSettings::default(),
            active_profile_index: 0,
            profiles: vec![ProjectProfile::default()],
            desktop_shortcut_created: false,
            last_seen_changelog_version: String::new(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        app_base_dir().join("hbx-packer-config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&content) {
                if cfg.profiles.is_empty() {
                    cfg.profiles.push(ProjectProfile::default());
                }
                if cfg.active_profile_index >= cfg.profiles.len() {
                    cfg.active_profile_index = 0;
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json).with_context(|| format!("写入配置失败: {}", path.display()))?;
        Ok(())
    }

    pub fn active_profile(&self) -> &ProjectProfile {
        let idx = self
            .active_profile_index
            .min(self.profiles.len().saturating_sub(1));
        &self.profiles[idx]
    }

    pub fn active_profile_mut(&mut self) -> &mut ProjectProfile {
        if self.profiles.is_empty() {
            self.profiles.push(ProjectProfile::default());
        }
        let idx = self
            .active_profile_index
            .min(self.profiles.len().saturating_sub(1));
        self.active_profile_index = idx;
        &mut self.profiles[idx]
    }
}

pub fn app_base_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let is_target_dir = parent
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n == "debug" || n == "release")
                && parent
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n == "target");
            if !is_target_dir {
                return parent.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\")
}
