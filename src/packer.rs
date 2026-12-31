use crate::config::{
    AbiPreset, CertMode, GlobalSettings, ManifestInfo, PackageType, ProjectProfile,
    ResourceSourceMode, SigningConfig,
};
use crate::env_check::{
    EnvStatus, copy_dir_recursive, find_app_module_dir, hidden_command, write_local_properties,
};
use anyhow::{Context, Result, bail};
use chrono::Local;
use image::imageops::FilterType;
use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use walkdir::WalkDir;

/// 格式化耗时为易读的中文文本（如 "12.3 秒"、"1 分 23.4 秒"）
pub fn format_duration(duration: Duration) -> String {
    let total_secs = duration.as_secs_f64();
    if total_secs < 60.0 {
        format!("{total_secs:.1} 秒")
    } else {
        let total_whole = duration.as_secs();
        let hours = total_whole / 3600;
        let mins = (total_whole % 3600) / 60;
        let rem_secs = total_secs - (hours * 3600 + mins * 60) as f64;
        if hours > 0 {
            format!("{hours} 小时 {mins} 分 {rem_secs:.1} 秒")
        } else {
            format!("{mins} 分 {rem_secs:.1} 秒")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackAction {
    /// 完整打包（根据 profile.package_type 决定 Release 或 Debug）
    BuildApk,
    /// 仅同步资源与配置，不执行 Gradle 编译
    SyncOnly,
}

/// 从项目目录或导出目录中智能解析 (AppID, www资源目录)
pub fn detect_uni_resource(input_dir: &Path) -> Option<(String, PathBuf)> {
    if !input_dir.exists() || !input_dir.is_dir() {
        return None;
    }

    let dir_name = input_dir.file_name().and_then(|s| s.to_str()).unwrap_or("");

    // 情况 1：选的就是 www 目录，父目录是 __UNI__XXXX
    if dir_name.eq_ignore_ascii_case("www") {
        if let Some(parent_name) = input_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
        {
            if parent_name.starts_with("__UNI__") || input_dir.join("manifest.json").exists() {
                return Some((parent_name.to_string(), input_dir.to_path_buf()));
            }
        }
    }

    // 情况 2：选的是 __UNI__XXXX 目录
    if input_dir.join("www").is_dir() {
        return Some((dir_name.to_string(), input_dir.join("www")));
    }

    // 情况 3：直接指向 dist/build/app
    if input_dir.join("manifest.json").exists() && input_dir.join("app-service.js").exists() {
        let app_id = read_appid_from_manifest(&input_dir.join("manifest.json"))
            .unwrap_or_else(|| "__UNI__CUSTOM".to_string());
        return Some((app_id, input_dir.to_path_buf()));
    }

    // 情况 4：选的是 uni-app / unibest 项目根目录或 unpackage/resources
    let candidate_roots = [
        input_dir.join("dist").join("build").join("app"),
        input_dir.join("dist").join("build").join("app-plus"),
        input_dir.join("unpackage").join("resources"),
        input_dir.to_path_buf(),
        input_dir.join("dist").join("dev").join("app"),
    ];

    for root in candidate_roots {
        if !root.exists() {
            continue;
        }
        if root.join("manifest.json").exists() && root.join("app-service.js").exists() {
            let app_id = read_appid_from_manifest(&root.join("manifest.json"))
                .unwrap_or_else(|| "__UNI__CUSTOM".to_string());
            return Some((app_id, root));
        }
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("__UNI__") && p.join("www").is_dir() {
                        return Some((name, p.join("www")));
                    }
                }
            }
        }
    }

    None
}

fn read_appid_from_manifest(manifest_path: &Path) -> Option<String> {
    let text = fs::read_to_string(manifest_path).ok()?;
    let re = Regex::new(r#""id"\s*:\s*"([^"]+)""#).ok()?;
    if let Some(id) = re
        .captures(&text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
    {
        return Some(id);
    }
    let re2 = Regex::new(r#""appid"\s*:\s*"([^"]+)""#).ok()?;
    re2.captures(&text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// 一键从前端源码目录构建 uni-app App 资源
pub fn build_frontend_resources(
    source_dir: &Path,
    custom_cmd: &str,
    mut log: impl FnMut(String),
) -> Result<(String, PathBuf)> {
    if !source_dir.exists() {
        bail!("项目目录不存在: {}", source_dir.display());
    }

    let cmd_str = if !custom_cmd.trim().is_empty() {
        custom_cmd.trim().to_string()
    } else if source_dir.join("pnpm-lock.yaml").exists() {
        "pnpm build:app".to_string()
    } else if source_dir.join("yarn.lock").exists() {
        "yarn build:app".to_string()
    } else {
        "npm run build:app".to_string()
    };

    log(format!("开始编译前端项目资源: {cmd_str}"));
    log(format!("工作目录: {}", source_dir.display()));

    let mut child = hidden_command("cmd")
        .args(["/C", &cmd_str])
        .current_dir(source_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("无法启动前端构建命令: {cmd_str}"))?;

    stream_child_output(&mut child, &mut log)?;

    let status = child.wait()?;
    if !status.success() {
        bail!("前端项目编译失败，退出码: {:?}", status.code());
    }

    if let Some((app_id, www_dir)) = detect_uni_resource(source_dir) {
        log(format!(
            "前端编译完成！已自动定位资源 ({app_id}): {}",
            www_dir.display()
        ));
        Ok((app_id, www_dir))
    } else {
        bail!("前端编译命令已结束，但未找到 dist/build/app 或 unpackage/resources/__UNI__xxx 资源目录")
    }
}

/// 一键使用本机 keytool 生成 Android 签名证书 (.keystore)
pub fn generate_keystore(
    env: &EnvStatus,
    output_path: &Path,
    alias: &str,
    password: &str,
    mut log: impl FnMut(String),
) -> Result<()> {
    let keytool = env
        .keytool_path
        .as_ref()
        .context("未找到 JDK keytool.exe，请先确认 JDK 已正确安装")?;

    if password.len() < 6 {
        bail!("证书密码长度至少需要 6 位");
    }
    if alias.trim().is_empty() {
        bail!("证书别名不能为空");
    }

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if output_path.exists() {
        fs::remove_file(output_path)?;
    }

    log(format!(
        "正在生成签名证书: {} (alias={})",
        output_path.display(),
        alias
    ));

    let out = hidden_command(keytool)
        .args([
            "-genkeypair",
            "-v",
            "-keystore",
            &output_path.to_string_lossy(),
            "-alias",
            alias.trim(),
            "-keyalg",
            "RSA",
            "-keysize",
            "2048",
            "-validity",
            "36500",
            "-storepass",
            password,
            "-keypass",
            password,
            "-dname",
            "CN=UniApp, OU=Dev, O=Company, L=City, ST=Province, C=CN",
        ])
        .output()
        .context("执行 keytool 失败")?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("生成签名证书失败: {err}");
    }

    log(format!("签名证书生成成功: {}", output_path.display()));
    Ok(())
}

/// 执行完整的本地打包流程（自动读取 manifest -> 可选前端编译 -> 同步资源与图标 -> Gradle 编译 -> 归档 APK）
pub fn run_pack(
    global: &GlobalSettings,
    profile: &ProjectProfile,
    env: &EnvStatus,
    action: PackAction,
    mut log: impl FnMut(String),
) -> Result<Option<PathBuf>> {
    let started = Instant::now();
    let is_release = profile.package_type == PackageType::Release
        && profile.signing.cert_mode == CertMode::CustomKeystore;

    let title = match action {
        PackAction::SyncOnly => "仅同步资源与配置",
        PackAction::BuildApk => {
            if is_release {
                "打正式包 (Release / 自有证书)"
            } else if profile.signing.cert_mode == CertMode::PublicTest {
                "打测试包 (公共测试证书)"
            } else {
                "打调试测试包 (Debug)"
            }
        }
    };
    log(format!("========== 开始任务: {title} =========="));

    // 1. 校验编译、AppKey 与签名环境（提前到最开始，避免浪费时间编译后才失败）
    let template_dir = PathBuf::from(global.template_project_path.trim());
    let app_module_early = find_app_module_dir(&template_dir);

    let use_custom_signing = profile.signing.cert_mode == CertMode::CustomKeystore
        && (is_release || !profile.signing.keystore_path.trim().is_empty());

    if action == PackAction::BuildApk {
        let manifest_xml_early = app_module_early
            .as_ref()
            .map(|m| m.join("src").join("main").join("AndroidManifest.xml"));
        validate_dcloud_appkey(&profile.dcloud_appkey, manifest_xml_early.as_deref())?;

        if env.jdk_path.is_none() {
            bail!("未检测到 JDK，无法执行 Gradle 编译");
        }
        if env.sdk_path.is_none() {
            bail!("未检测到 Android SDK，无法执行 Gradle 编译");
        }
        if is_release || use_custom_signing {
            validate_signing(&profile.signing)?;
            verify_keystore_signing(env, &profile.signing, &mut log)?;
        }
    }

    // 2. 读取项目 manifest.json / manifest.config.ts
    let project_dir = PathBuf::from(profile.project_dir.trim());
    let manifest = ManifestInfo::load_from_project(&project_dir);

    // 2. 校验内置模板工程
    let app_module = app_module_early.with_context(|| {
        "内置 Android 模板工程未初始化或结构无效，请先展开顶部「离线打包环境设置」选择 DCloud 离线 SDK 并初始化模板工程"
    })?;

    // 3. 确定最终打包元数据（优先界面填写值，否则自动用 manifest.config.ts / manifest.json）
    let app_name = first_non_empty(&[&profile.override_app_name, &manifest.app_name, "UniApp"]);
    let version_name =
        first_non_empty(&[&profile.override_version_name, &manifest.version_name, "1.0.0"]);
    let version_code =
        first_non_empty(&[&profile.override_version_code, &manifest.version_code, "100"]);
    let package_name = first_non_empty(&[&profile.package_name, &manifest.default_package_name]);

    if package_name.is_empty() {
        bail!("Android 包名不能为空");
    }

    // 3.5 若界面版本号与项目 manifest.config.ts / manifest.json 不同，打包前自动同步回写，确保前后端版本号一致
    if project_dir.exists()
        && (version_name != manifest.version_name || version_code != manifest.version_code)
    {
        let updated =
            ManifestInfo::write_version_to_project(&project_dir, &version_name, &version_code)?;
        if !updated.is_empty() {
            log(format!(
                "已同步版本号 v{version_name} ({version_code}) 写回项目: {}",
                updated.join(", ")
            ));
        }
    }

    // 4. 获取前端打包资源目录（支持自动编译源码或复用已有产物）
    let (detected_id, www_src) = if !profile.custom_resource_dir.trim().is_empty() {
        let custom_dir = PathBuf::from(profile.custom_resource_dir.trim());
        detect_uni_resource(&custom_dir).with_context(|| {
            format!(
                "无法在自定义资源目录「{}」中识别有效的 HBuilderX 打包资源",
                profile.custom_resource_dir
            )
        })?
    } else if profile.resource_source_mode == ResourceSourceMode::BuildFromSource {
        build_frontend_resources(&project_dir, &profile.frontend_build_cmd, &mut log)?
    } else {
        detect_uni_resource(&project_dir).with_context(|| {
            format!(
                "未在项目「{}」中找到已编译的 dist/build/app 或 unpackage/resources 资源，请勾选「自动编译前端源码」或先在项目内构建",
                project_dir.display()
            )
        })?
    };

    let app_id = first_non_empty(&[&manifest.app_id, &detected_id]);
    if app_id.is_empty() {
        bail!("未能识别离线打包 AppID，请检查项目 src/manifest.json 中的 appid 字段");
    }

    log(format!(
        "项目信息: {app_name} | 包名={package_name} | AppID={app_id} | v{version_name} ({version_code})"
    ));
    log(format!("前端资源源目录: {}", www_src.display()));

    // 5. 同步 local.properties 与 gradle.properties（允许中文路径 + 统一 UTF-8）
    if let Some(sdk_path) = &env.sdk_path {
        write_local_properties(&template_dir, sdk_path)?;
    }
    ensure_gradle_properties(&template_dir)?;

    // 6. 替换 assets/apps/<AppID>/www，并同步修正本地资源内的 www/manifest.json（版本号/应用名/AppID/包名）
    let apps_dir = app_module.join("src").join("main").join("assets").join("apps");
    if apps_dir.exists() {
        for entry in fs::read_dir(&apps_dir)?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                fs::remove_dir_all(&p)?;
            }
        }
    }
    let target_www = apps_dir.join(&app_id).join("www");
    fs::create_dir_all(&target_www)?;
    copy_dir_recursive(&www_src, &target_www)?;
    log(format!("已同步前端资源到: {}", target_www.display()));

    if update_www_manifest_json(
        &target_www,
        &app_id,
        &app_name,
        &version_name,
        &version_code,
        &package_name,
        profile.abi_preset,
    )? {
        log(format!(
            "已同步更新本地资源 www/manifest.json -> id={app_id}, name={app_name}, v{version_name} ({version_code})"
        ));
    }

    // 7. 更新 assets/data/dcloud_control.xml（appid + appver）
    let control_xml = app_module
        .join("src")
        .join("main")
        .join("assets")
        .join("data")
        .join("dcloud_control.xml");
    update_dcloud_control_xml(&control_xml, &app_id, &version_name)?;
    log(format!(
        "已更新 dcloud_control.xml -> appid={app_id}, appver={version_name}"
    ));

    // 8. 更新 strings.xml (app_name)
    let strings_xml = app_module
        .join("src")
        .join("main")
        .join("res")
        .join("values")
        .join("strings.xml");
    update_strings_xml(&strings_xml, &app_name)?;

    // 9. 更新 app/build.gradle (namespace / applicationId / apk.applicationId / versionCode / versionName / signingConfigs)
    let build_gradle = app_module.join("build.gradle");
    let old_namespace = read_gradle_namespace(&build_gradle);
    let mut old_packages: Vec<String> = vec![
        "com.android.simple".to_string(),
        "com.android.HelloH5".to_string(),
        "com.HBuilder.integrate".to_string(),
    ];
    if let Some(old_ns) = old_namespace {
        if !old_ns.is_empty() && !old_packages.iter().any(|p| p == &old_ns) {
            old_packages.push(old_ns);
        }
    }
    let old_pkg_refs: Vec<&str> = old_packages.iter().map(|s| s.as_str()).collect();

    update_build_gradle(
        &build_gradle,
        &package_name,
        &version_name,
        &version_code,
        profile.abi_preset,
        &profile.signing,
        use_custom_signing,
        &mut log,
    )?;

    // 10. 更新 AndroidManifest.xml (dcloud_appkey + 包名/旧包名权限/版本号 + 正式包移除 debuggable) 与 Java wxapi 包路径
    let manifest_xml = app_module.join("src").join("main").join("AndroidManifest.xml");
    if !profile.dcloud_appkey.trim().is_empty() {
        update_manifest_appkey(&manifest_xml, profile.dcloud_appkey.trim())?;
        log("已更新 AndroidManifest.xml 中的 dcloud_appkey".to_string());
    } else if !has_valid_manifest_appkey(&manifest_xml) {
        log("[警告] 未填写 DCloud AppKey，AndroidManifest.xml 仍为默认占位值，直接打包安装将报错".to_string());
    }

    if update_manifest_metadata(
        &manifest_xml,
        &package_name,
        &version_name,
        &version_code,
        &old_pkg_refs,
        is_release,
    )? {
        log(format!(
            "已同步更新 AndroidManifest.xml 中的包名与版本配置 -> {package_name}"
        ));
    }

    let perm_entries = collect_manifest_permissions(&project_dir, &target_www)?;
    let synced_perms = sync_manifest_permissions(&manifest_xml, &perm_entries)?;
    if synced_perms > 0 {
        let highlights: Vec<&str> = perm_entries
            .iter()
            .filter(|e| e.tag == "uses-permission")
            .filter_map(|e| e.name.strip_prefix("android.permission."))
            .filter(|short| {
                matches!(
                    *short,
                    "CAMERA"
                        | "FLASHLIGHT"
                        | "BLUETOOTH"
                        | "BLUETOOTH_ADMIN"
                        | "BLUETOOTH_SCAN"
                        | "BLUETOOTH_CONNECT"
                        | "ACCESS_FINE_LOCATION"
                        | "ACCESS_COARSE_LOCATION"
                        | "USE_FINGERPRINT"
                        | "RECORD_AUDIO"
                )
            })
            .collect();
        if highlights.is_empty() {
            log(format!(
                "已同步 {synced_perms} 项 Android 权限/特性到 AndroidManifest.xml"
            ));
        } else {
            log(format!(
                "已同步 {synced_perms} 项 Android 权限/特性到 AndroidManifest.xml（含 {}）",
                highlights.join(", ")
            ));
        }
    }

    let moved_java = migrate_template_java_packages(&app_module, &package_name, &old_pkg_refs, &mut log)?;
    if moved_java > 0 {
        log(format!(
            "已将模板中 {moved_java} 个 Java 类包名同步迁移至 {package_name}"
        ));
    }

    // 11. 替换应用图标：优先手动覆盖，其次自动使用 manifest.json 中配置的 Android 图标
    if !profile.override_icon_path.trim().is_empty() {
        let icon_src = PathBuf::from(profile.override_icon_path.trim());
        if icon_src.exists() {
            replace_app_icons_from_single(&app_module, &icon_src, &mut log)?;
        }
    } else if !manifest.android_icons.is_empty() {
        replace_app_icons_from_manifest(&app_module, &manifest.android_icons, &mut log)?;
    }

    // 12. 替换开屏启动图：手动覆盖 > manifest.json 配置 > 自动生成「白底 + 应用图标/名称」通用开屏页
    if !profile.override_splash_path.trim().is_empty() {
        let splash_src = PathBuf::from(profile.override_splash_path.trim());
        if splash_src.exists() {
            crate::splash::apply_custom_splash(&app_module, &splash_src, "手动覆盖开屏图", &mut log)?;
        } else {
            bail!("指定的开屏启动图文件不存在: {}", splash_src.display());
        }
    } else if let Some(manifest_splash) = &manifest.android_splash {
        crate::splash::apply_custom_splash(
            &app_module,
            manifest_splash,
            "manifest.json 开屏图",
            &mut log,
        )?;
    } else {
        let splash_icon = if !profile.override_icon_path.trim().is_empty()
            && Path::new(profile.override_icon_path.trim()).exists()
        {
            Some(PathBuf::from(profile.override_icon_path.trim()))
        } else if let Some(best) = &manifest.best_icon_path {
            Some(best.clone())
        } else {
            ["drawable-xxxhdpi", "drawable-xxhdpi", "drawable-xhdpi", "drawable"]
                .iter()
                .map(|d| {
                    app_module
                        .join("src")
                        .join("main")
                        .join("res")
                        .join(d)
                        .join("icon.png")
                })
                .find(|p| p.exists())
        };
        crate::splash::generate_common_splash(
            &app_module,
            splash_icon.as_deref(),
            &app_name,
            &mut log,
        )?;
    }

    if action == PackAction::SyncOnly {
        log(format!(
            "========== 资源与配置同步完成（总耗时 {}） ==========",
            format_duration(started.elapsed())
        ));
        return Ok(None);
    }

    // 13. 校验编译环境
    let jdk_path = env
        .jdk_path
        .as_ref()
        .context("未检测到 JDK，无法执行 Gradle 编译")?;
    let sdk_path = env
        .sdk_path
        .as_ref()
        .context("未检测到 Android SDK，无法执行 Gradle 编译")?;

    // 14. 执行 Gradle 编译
    let gradlew = template_dir.join("gradlew.bat");
    if !gradlew.exists() {
        bail!("模板工程缺少 gradlew.bat: {}", gradlew.display());
    }

    let task = if is_release {
        "assembleRelease"
    } else {
        "assembleDebug"
    };

    log(format!("开始执行 Gradle 编译: gradlew.bat {task} ..."));
    let mut cmd = hidden_command("cmd");
    cmd.args(["/C", "gradlew.bat", task, "--console=plain"])
        .current_dir(&template_dir)
        .env("JAVA_HOME", jdk_path)
        .env("ANDROID_HOME", sdk_path)
        .env("ANDROID_SDK_ROOT", sdk_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let current_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{};{}", jdk_path.join("bin").display(), current_path);
    cmd.env("PATH", new_path);

    let mut child = cmd.spawn().context("启动 Gradle 进程失败")?;
    stream_child_output(&mut child, &mut log)?;

    let status = child.wait()?;
    if !status.success() {
        bail!("Gradle 编译失败，退出码: {:?}", status.code());
    }

    // 15. 归档输出 APK
    let apk_dir = app_module.join("build").join("outputs").join("apk");
    let built_apk = find_latest_apk(&apk_dir, is_release)
        .context("Gradle 编译成功，但未在 build/outputs/apk 找到生成的 .apk 文件")?;

    let output_dir = PathBuf::from(global.output_dir.trim());
    fs::create_dir_all(&output_dir)?;

    let safe_name = sanitize_filename(&app_name);
    let tag = if is_release { "release" } else { "debug" };
    let ts = Local::now().format("%Y%m%d_%H%M%S");
    let dest_apk = output_dir.join(format!("{safe_name}_v{version_name}_{tag}_{ts}.apk"));

    fs::copy(&built_apk, &dest_apk)?;
    log(format!("APK 已输出: {}", dest_apk.display()));
    log(format!(
        "========== 打包全部完成（总耗时 {}） ==========",
        format_duration(started.elapsed())
    ));

    Ok(Some(dest_apk))
}

fn first_non_empty(candidates: &[&str]) -> String {
    for c in candidates {
        let t = c.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    String::new()
}

pub fn validate_signing(signing: &SigningConfig) -> Result<()> {
    if signing.keystore_path.trim().is_empty() {
        bail!("请选择自有证书文件 (.keystore / .jks)，或切换为「使用公共测试证书」");
    }
    if !Path::new(signing.keystore_path.trim()).exists() {
        bail!("签名证书文件不存在: {}", signing.keystore_path);
    }
    if signing.store_password.is_empty() {
        bail!("证书库密码不能为空");
    }
    if signing.key_alias.trim().is_empty() {
        bail!("证书别名不能为空");
    }
    Ok(())
}

/// 打包前使用 keytool 只读预校验：证书库密码、证书别名、证书私钥密码
pub fn verify_keystore_signing(
    env: &EnvStatus,
    signing: &SigningConfig,
    mut log: impl FnMut(String),
) -> Result<()> {
    validate_signing(signing)?;

    let keytool = env
        .keytool_path
        .as_ref()
        .context("未找到 JDK keytool.exe，无法校验签名证书")?;

    let ks_path = signing.keystore_path.trim();
    let alias = signing.key_alias.trim();
    let store_pw = &signing.store_password;
    let key_pw = if signing.key_password.is_empty() {
        store_pw.as_str()
    } else {
        signing.key_password.as_str()
    };

    log("正在预校验签名证书密码与别名...".to_string());

    // 步骤 1：校验 keystore 文件与证书库密码
    let out1 = hidden_command(keytool)
        .args(["-list", "-keystore", ks_path, "-storepass", store_pw])
        .output()
        .context("执行 keytool 校验证书库密码失败")?;
    if !out1.status.success() {
        bail!("证书库密码不正确，或证书文件已损坏（请检查密码大小写及前后空格）");
    }

    // 步骤 2：校验证书别名是否存在，并顺便提取 MD5 / SHA1 / SHA256 方便去 DCloud 申请 AppKey
    let out2 = hidden_command(keytool)
        .args([
            "-list",
            "-v",
            "-keystore",
            ks_path,
            "-alias",
            alias,
            "-storepass",
            store_pw,
        ])
        .output()
        .context("执行 keytool 校验证书别名失败")?;
    if !out2.status.success() {
        bail!("证书库密码正确，但找不到别名「{alias}」（请检查证书别名拼写和大小写）");
    }
    let cert_detail = String::from_utf8_lossy(&out2.stdout);
    let mut fingerprints = Vec::new();
    let mut has_md5 = false;
    for line in cert_detail.lines() {
        let t = line.trim();
        if t.starts_with("MD5:") {
            has_md5 = true;
            fingerprints.push(t.to_string());
        } else if t.starts_with("SHA1:") || t.starts_with("SHA256:") {
            fingerprints.push(t.to_string());
        }
    }
    // JDK 17+ 的 keytool -list -v 默认不再输出 MD5，这里通过导出 DER + certutil 补齐 MD5
    if !has_md5 {
        if let Some(md5) = compute_keystore_cert_md5(keytool, ks_path, alias, store_pw) {
            fingerprints.insert(0, format!("MD5: {md5}"));
        }
    }

    // 步骤 3：通过导出到临时文件只读校验私钥密码（不修改原证书）
    let temp_p12 = std::env::temp_dir().join(format!(
        "hbx_keycheck_{}_{}.p12",
        std::process::id(),
        Local::now().timestamp_millis()
    ));
    let _ = fs::remove_file(&temp_p12);

    let out3 = hidden_command(keytool)
        .args([
            "-importkeystore",
            "-srckeystore",
            ks_path,
            "-srcalias",
            alias,
            "-srcstorepass",
            store_pw,
            "-srckeypass",
            key_pw,
            "-destkeystore",
            &temp_p12.to_string_lossy(),
            "-deststoretype",
            "PKCS12",
            "-deststorepass",
            "check123",
            "-destkeypass",
            "check123",
            "-noprompt",
        ])
        .output()
        .context("执行 keytool 校验证书私钥密码失败")?;

    let _ = fs::remove_file(&temp_p12);

    if !out3.status.success() {
        bail!("证书库密码和别名均正确，但「证书私钥密码」不正确（请填写正确的私钥密码）");
    }

    log(format!("签名证书校验通过 (alias={alias})"));
    for fp in fingerprints {
        log(format!("  证书指纹 -> {fp}"));
    }
    Ok(())
}

fn update_www_manifest_json(
    www_dir: &Path,
    app_id: &str,
    app_name: &str,
    version_name: &str,
    version_code: &str,
    package_name: &str,
    abi_preset: AbiPreset,
) -> Result<bool> {
    let manifest_path = www_dir.join("manifest.json");
    if !manifest_path.exists() {
        return Ok(false);
    }
    let raw = fs::read_to_string(&manifest_path)?;
    let cleaned = crate::config::strip_json_comments(&raw);
    let mut val: serde_json::Value = serde_json::from_str(&cleaned)
        .with_context(|| format!("解析本地资源 manifest.json 失败: {}", manifest_path.display()))?;

    let Some(root) = val.as_object_mut() else {
        return Ok(false);
    };

    root.insert("id".to_string(), serde_json::Value::String(app_id.to_string()));
    if root.contains_key("appid") {
        root.insert("appid".to_string(), serde_json::Value::String(app_id.to_string()));
    }
    root.insert("name".to_string(), serde_json::Value::String(app_name.to_string()));

    // DCloud 本地资源 manifest.json 的核心版本字段：version.name 与 version.code
    let version_entry = root
        .entry("version".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if let Some(ver_obj) = version_entry.as_object_mut() {
        ver_obj.insert(
            "name".to_string(),
            serde_json::Value::String(version_name.to_string()),
        );
        ver_obj.insert(
            "code".to_string(),
            serde_json::Value::String(version_code.to_string()),
        );
    } else {
        *version_entry = serde_json::json!({
            "name": version_name,
            "code": version_code,
        });
    }

    // 兼容部分构建产物顶层仍带 versionName / versionCode 的情况
    if root.contains_key("versionName") {
        root.insert(
            "versionName".to_string(),
            serde_json::Value::String(version_name.to_string()),
        );
    }
    if root.contains_key("versionCode") {
        root.insert(
            "versionCode".to_string(),
            serde_json::Value::String(version_code.to_string()),
        );
    }

    // 若存在 plus.distribute.google.package 或 app-plus.distribute.android.package，同步包名
    if let Some(pkg_slot) = val.pointer_mut("/plus/distribute/google/package") {
        *pkg_slot = serde_json::Value::String(package_name.to_string());
    }
    if let Some(pkg_slot) = val.pointer_mut("/app-plus/distribute/android/package") {
        *pkg_slot = serde_json::Value::String(package_name.to_string());
    }

    // 同步 abiFilters 到本地资源 manifest.json（若节点存在）
    let abi_json = serde_json::Value::Array(
        abi_preset
            .abi_list()
            .iter()
            .map(|a| serde_json::Value::String((*a).to_string()))
            .collect(),
    );
    if let Some(abi_slot) = val.pointer_mut("/plus/distribute/google/abiFilters") {
        *abi_slot = abi_json.clone();
    }
    if let Some(abi_slot) = val.pointer_mut("/app-plus/distribute/android/abiFilters") {
        *abi_slot = abi_json;
    }

    let formatted = serde_json::to_string_pretty(&val)?;
    fs::write(&manifest_path, formatted)?;
    Ok(true)
}

fn update_dcloud_control_xml(path: &Path, app_id: &str, version_name: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        let content = fs::read_to_string(path)?;
        let re_id = Regex::new(r#"appid="[^"]*""#)?;
        let re_ver = Regex::new(r#"appver="[^"]*""#)?;
        let updated = if re_id.is_match(&content) {
            let mut s = re_id
                .replace_all(&content, format!(r#"appid="{app_id}""#))
                .to_string();
            if re_ver.is_match(&s) {
                s = re_ver
                    .replace_all(&s, format!(r#"appver="{version_name}""#))
                    .to_string();
            } else {
                s = re_id
                    .replace_all(&s, format!(r#"appid="{app_id}" appver="{version_name}""#))
                    .to_string();
            }
            s
        } else {
            default_dcloud_control_xml(app_id, version_name)
        };
        fs::write(path, updated)?;
    } else {
        fs::write(path, default_dcloud_control_xml(app_id, version_name))?;
    }
    Ok(())
}

fn default_dcloud_control_xml(app_id: &str, version_name: &str) -> String {
    format!(
        r#"<hbuilder version="1.9.9.81900">
    <apps>
        <app appid="{app_id}" appver="{version_name}"/>
    </apps>
</hbuilder>
"#
    )
}

fn update_strings_xml(path: &Path, app_name: &str) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let escaped = app_name
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "\\'");
    let content = fs::read_to_string(path)?;
    let re = Regex::new(r#"(<string\s+name="app_name"[^>]*>)[^<]*(</string>)"#)?;
    let updated = if re.is_match(&content) {
        re.replace(&content, format!("${{1}}{escaped}${{2}}"))
            .to_string()
    } else {
        content.replace(
            "</resources>",
            &format!("    <string name=\"app_name\">{escaped}</string>\n</resources>"),
        )
    };
    fs::write(path, updated)?;
    Ok(())
}

fn is_placeholder_appkey(val: &str) -> bool {
    let t = val.trim();
    t.is_empty()
        || t.contains("dev.dcloud.net.cn")
        || t.contains("申请签名")
        || t.contains("请填写")
        || t.contains("appkey")
}

fn read_manifest_appkey(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let re_a = Regex::new(
        r#"<meta-data\b[^>]*\bandroid:name="dcloud_appkey"[^>]*\bandroid:value="([^"]*)"[^>]*/?>"#,
    )
    .ok()?;
    if let Some(v) = re_a
        .captures(&content)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
    {
        return Some(v);
    }
    let re_b = Regex::new(
        r#"<meta-data\b[^>]*\bandroid:value="([^"]*)"[^>]*\bandroid:name="dcloud_appkey"[^>]*/?>"#,
    )
    .ok()?;
    re_b.captures(&content)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn has_valid_manifest_appkey(path: &Path) -> bool {
    read_manifest_appkey(path).is_some_and(|v| !is_placeholder_appkey(&v))
}

pub fn validate_dcloud_appkey(appkey: &str, manifest_xml: Option<&Path>) -> Result<()> {
    let trimmed = appkey.trim();
    if trimmed.is_empty() {
        if let Some(path) = manifest_xml {
            if has_valid_manifest_appkey(path) {
                return Ok(());
            }
        }
        bail!(
            "未填写 DCloud AppKey！离线打包必须在 DCloud 开发者中心 (https://dev.dcloud.net.cn/) 申请 Android 离线打包 AppKey 并填入界面，否则安装后打开会提示「未配置 appkey 或配置错误」（可先点击「校验密码」获取证书 MD5/SHA1/SHA256 指纹）"
        );
    }
    if is_placeholder_appkey(trimmed) {
        bail!("DCloud AppKey 不能为默认占位文字，请填写从 https://dev.dcloud.net.cn/ 申请到的真实 AppKey");
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        bail!("DCloud AppKey 中包含空格或换行符，请检查粘贴内容");
    }
    Ok(())
}

fn compute_keystore_cert_md5(
    keytool: &Path,
    ks_path: &str,
    alias: &str,
    store_pw: &str,
) -> Option<String> {
    let tmp_cer = std::env::temp_dir().join(format!(
        "hbx_cert_{}_{}.der",
        std::process::id(),
        Local::now().timestamp_millis()
    ));
    let _ = fs::remove_file(&tmp_cer);

    let exported = hidden_command(keytool)
        .args([
            "-exportcert",
            "-keystore",
            ks_path,
            "-alias",
            alias,
            "-storepass",
            store_pw,
            "-file",
            &tmp_cer.to_string_lossy(),
        ])
        .output()
        .ok()?;
    if !exported.status.success() || !tmp_cer.exists() {
        let _ = fs::remove_file(&tmp_cer);
        return None;
    }

    let hash_out = hidden_command("certutil")
        .args(["-hashfile", &tmp_cer.to_string_lossy(), "MD5"])
        .output()
        .ok();
    let _ = fs::remove_file(&tmp_cer);

    let out = hash_out?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let clean: String = line
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if clean.len() == 32 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
            let upper = clean.to_ascii_uppercase();
            let colon_sep = upper
                .as_bytes()
                .chunks(2)
                .map(|c| std::str::from_utf8(c).unwrap_or(""))
                .collect::<Vec<_>>()
                .join(":");
            return Some(colon_sep);
        }
    }
    None
}

fn update_manifest_appkey(path: &Path, appkey: &str) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(path)?;
    let re_a = Regex::new(
        r#"(<meta-data\b[^>]*\bandroid:name="dcloud_appkey"[^>]*\bandroid:value=")[^"]*("[^>]*/?>)"#,
    )?;
    let re_b = Regex::new(
        r#"(<meta-data\b[^>]*\bandroid:value=")[^"]*("[^>]*\bandroid:name="dcloud_appkey"[^>]*/?>)"#,
    )?;
    let updated = if re_a.is_match(&content) {
        re_a.replace_all(&content, format!("${{1}}{appkey}${{2}}"))
            .to_string()
    } else if re_b.is_match(&content) {
        re_b.replace_all(&content, format!("${{1}}{appkey}${{2}}"))
            .to_string()
    } else {
        content.replace(
            "</application>",
            &format!(
                "        <meta-data android:name=\"dcloud_appkey\" android:value=\"{appkey}\" />\n    </application>"
            ),
        )
    };
    fs::write(path, updated)?;
    Ok(())
}

fn is_valid_java_package(pkg: &str) -> bool {
    let parts: Vec<&str> = pkg.split('.').collect();
    if parts.len() < 2 {
        return false;
    }
    parts.iter().all(|seg| {
        let mut chars = seg.chars();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            }
            _ => false,
        }
    })
}

fn read_gradle_namespace(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let re = Regex::new(r#"(?m)^\s*namespace\s*=?\s*["']([^"']+)["']"#).ok()?;
    re.captures(&content)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn update_manifest_metadata(
    path: &Path,
    package_name: &str,
    version_name: &str,
    version_code: &str,
    old_packages: &[&str],
    strip_debuggable: bool,
) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let original = fs::read_to_string(path)?;
    let mut updated = original.clone();

    // 1. 若 <manifest ...> 标签上存在 package="..."（旧版 AGP 模板），同步替换
    let re_manifest_pkg = Regex::new(r#"(<manifest\b[^>]*\bpackage=")[^"]*(")"#)?;
    if re_manifest_pkg.is_match(&updated) {
        updated = re_manifest_pkg
            .replace(&updated, format!("${{1}}{package_name}${{2}}"))
            .to_string();
    }

    // 2. 若 <manifest ...> 标签上存在 android:versionCode / android:versionName，同步替换
    let re_manifest_vc = Regex::new(r#"(<manifest\b[^>]*\bandroid:versionCode=")[^"]*(")"#)?;
    if re_manifest_vc.is_match(&updated) {
        updated = re_manifest_vc
            .replace(&updated, format!("${{1}}{version_code}${{2}}"))
            .to_string();
    }
    let re_manifest_vn = Regex::new(r#"(<manifest\b[^>]*\bandroid:versionName=")[^"]*(")"#)?;
    if re_manifest_vn.is_match(&updated) {
        updated = re_manifest_vn
            .replace(&updated, format!("${{1}}{version_name}${{2}}"))
            .to_string();
    }

    // 3. 正式包移除演示模板中残留的 android:debuggable="true"，避免触发安全或签名校验异常
    if strip_debuggable {
        let re_debuggable = Regex::new(r#"[ \t]*\r?\n?[ \t]*android:debuggable\s*=\s*"true""#)?;
        if re_debuggable.is_match(&updated) {
            updated = re_debuggable.replace_all(&updated, "").to_string();
        }
    }

    // 3. 替换模板遗留包名（如 com.HBuilder.integrate / com.android.HelloH5 / 上一次打包的旧包名）
    for old_pkg in old_packages {
        let old_pkg = old_pkg.trim();
        if old_pkg.is_empty() || old_pkg == package_name {
            continue;
        }
        let escaped = regex::escape(old_pkg);
        // 匹配作为包名前缀（后跟 .）或完整引号值的旧包名
        let re_prefix = Regex::new(&format!(r#"\b{escaped}\."#))?;
        updated = re_prefix
            .replace_all(&updated, format!("{package_name}."))
            .to_string();

        let re_exact = Regex::new(&format!(r#""{escaped}""#))?;
        updated = re_exact
            .replace_all(&updated, format!(r#""{package_name}""#))
            .to_string();
    }

    if updated != original {
        fs::write(path, updated)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

const MANIFEST_PERMS_START: &str = "<!-- >>> HBX_PACKER_PERMISSIONS_START -->";
const MANIFEST_PERMS_END: &str = "<!-- <<< HBX_PACKER_PERMISSIONS_END -->";

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManifestEntry {
    tag: String,
    name: String,
    xml_line: String,
}

fn parse_manifest_permission_entry(raw: &str) -> Option<ManifestEntry> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let re_tag = Regex::new(
        r#"<(uses-permission-sdk-23|uses-permission|uses-feature)\b([^>]*?)/?>"#,
    )
    .ok()?;
    let caps = re_tag.captures(trimmed)?;
    let tag = caps.get(1)?.as_str().to_string();
    let attrs_raw = caps.get(2)?.as_str();

    let re_attr =
        Regex::new(r#"([a-zA-Z_][a-zA-Z0-9_.:-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).ok()?;
    let mut name = String::new();
    let mut attrs: Vec<String> = Vec::new();
    for attr_cap in re_attr.captures_iter(attrs_raw) {
        let key = attr_cap.get(1)?.as_str();
        let val = attr_cap
            .get(2)
            .or_else(|| attr_cap.get(3))
            .map(|m| m.as_str().trim())
            .unwrap_or("");
        if val.is_empty() {
            continue;
        }
        if key == "android:name" {
            name = val.to_string();
        }
        attrs.push(format!(r#"{key}="{val}""#));
    }

    if name.is_empty() {
        return None;
    }

    let xml_line = format!("<{tag} {} />", attrs.join(" "));
    Some(ManifestEntry {
        tag,
        name,
        xml_line,
    })
}

fn push_unique_manifest_entry(
    raw: &str,
    out: &mut Vec<ManifestEntry>,
    seen: &mut HashSet<(String, String)>,
) {
    if let Some(entry) = parse_manifest_permission_entry(raw) {
        let key = (entry.tag.clone(), entry.name.clone());
        if seen.insert(key) {
            out.push(entry);
        }
    }
}

fn read_manifest_json_permissions(
    manifest_path: &Path,
    explicit_raw: &mut Vec<String>,
    enabled_modules: &mut HashSet<String>,
) {
    if !manifest_path.is_file() {
        return;
    }
    let Ok(raw) = fs::read_to_string(manifest_path) else {
        return;
    };
    let cleaned = crate::config::strip_json_comments(&raw);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&cleaned) else {
        return;
    };

    for ptr in [
        "/plus/distribute/google/permissions",
        "/app-plus/distribute/android/permissions",
    ] {
        if let Some(arr) = val.pointer(ptr).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    explicit_raw.push(s.to_string());
                }
            }
        }
    }

    for ptr in ["/permissions", "/app-plus/modules", "/plus/modules"] {
        if let Some(obj) = val.pointer(ptr).and_then(|v| v.as_object()) {
            for k in obj.keys() {
                enabled_modules.insert(k.to_ascii_lowercase());
            }
        }
    }
}

fn collect_manifest_permissions(
    project_dir: &Path,
    target_www: &Path,
) -> Result<Vec<ManifestEntry>> {
    let mut explicit_raw: Vec<String> = Vec::new();
    let mut enabled_modules: HashSet<String> = HashSet::new();

    // 1. 编译后前端资源 www/manifest.json（真源，覆盖自定义资源目录场景）
    read_manifest_json_permissions(
        &target_www.join("manifest.json"),
        &mut explicit_raw,
        &mut enabled_modules,
    );

    // 2. 项目源码目录 src/manifest.json 与 manifest.json（补全构建产物可能精简的声明）
    if project_dir.exists() {
        for rel in [
            PathBuf::from("src").join("manifest.json"),
            PathBuf::from("manifest.json"),
        ] {
            read_manifest_json_permissions(
                &project_dir.join(rel),
                &mut explicit_raw,
                &mut enabled_modules,
            );
        }
    }

    // 3. 原生插件 package.json 中的 Android 权限
    let plugins_dir = target_www.join("nativeplugins");
    if plugins_dir.is_dir() {
        for entry in fs::read_dir(&plugins_dir)?.flatten() {
            let pkg_json = entry.path().join("package.json");
            if !pkg_json.is_file() {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&pkg_json) {
                let cleaned = crate::config::strip_json_comments(&raw);
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&cleaned) {
                    if let Some(arr) = val
                        .pointer("/_dp_nativeplugin/android/permissions")
                        .and_then(|v| v.as_array())
                    {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                explicit_raw.push(s.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    let mut entries: Vec<ManifestEntry> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for raw in &explicit_raw {
        push_unique_manifest_entry(raw, &mut entries, &mut seen);
    }

    // 4. 根据启用的模块补齐必要的基础权限（防止 manifest 未手动勾选时遗漏）
    let mut module_fallbacks: Vec<&str> = Vec::new();
    if enabled_modules.contains("barcode") || enabled_modules.contains("camera") {
        module_fallbacks.extend([
            r#"<uses-permission android:name="android.permission.CAMERA" />"#,
            r#"<uses-permission android:name="android.permission.FLASHLIGHT" />"#,
            r#"<uses-permission android:name="android.permission.VIBRATE" />"#,
            r#"<uses-feature android:name="android.hardware.camera" />"#,
            r#"<uses-feature android:name="android.hardware.camera.autofocus" />"#,
        ]);
    }
    if enabled_modules.contains("bluetooth") {
        module_fallbacks.extend([
            r#"<uses-permission android:name="android.permission.BLUETOOTH" />"#,
            r#"<uses-permission android:name="android.permission.BLUETOOTH_ADMIN" />"#,
            r#"<uses-permission android:name="android.permission.BLUETOOTH_SCAN" />"#,
            r#"<uses-permission android:name="android.permission.BLUETOOTH_CONNECT" />"#,
            r#"<uses-permission android:name="android.permission.ACCESS_COARSE_LOCATION" />"#,
            r#"<uses-permission android:name="android.permission.ACCESS_FINE_LOCATION" />"#,
        ]);
    }
    if enabled_modules.contains("fingerprint") {
        module_fallbacks.push(
            r#"<uses-permission android:name="android.permission.USE_FINGERPRINT" />"#,
        );
    }

    for raw in module_fallbacks {
        push_unique_manifest_entry(raw, &mut entries, &mut seen);
    }

    Ok(entries)
}

fn sync_manifest_permissions(manifest_xml: &Path, entries: &[ManifestEntry]) -> Result<usize> {
    if !manifest_xml.exists() {
        return Ok(0);
    }
    let original = fs::read_to_string(manifest_xml)?;
    let nl = if original.contains("\r\n") { "\r\n" } else { "\n" };

    // 1. 移除旧的托管权限区块（保证跨项目切换与重复打包幂等）
    let mut cleaned = original.clone();
    if let (Some(s), Some(e)) = (
        cleaned.find(MANIFEST_PERMS_START),
        cleaned.find(MANIFEST_PERMS_END),
    ) {
        if e >= s {
            let mut remove_start = s;
            while remove_start > 0 {
                let prev = cleaned.as_bytes()[remove_start - 1];
                if prev == b' ' || prev == b'\t' {
                    remove_start -= 1;
                } else {
                    break;
                }
            }
            let mut remove_end = e + MANIFEST_PERMS_END.len();
            if cleaned[remove_end..].starts_with("\r\n") {
                remove_end += 2;
            } else if cleaned[remove_end..].starts_with('\n') {
                remove_end += 1;
            }
            if cleaned[remove_end..].starts_with("\r\n") {
                remove_end += 2;
            } else if cleaned[remove_end..].starts_with('\n') {
                remove_end += 1;
            }
            cleaned.replace_range(remove_start..remove_end, "");
        }
    }

    // 2. 扫描托管区块之外已存在的权限（忽略 XML 注释），避免重复声明
    let re_comment = Regex::new(r#"(?s)<!--.*?-->"#)?;
    let uncommented = re_comment.replace_all(&cleaned, "");
    let re_existing = Regex::new(
        r#"<(uses-permission-sdk-23|uses-permission|uses-feature)\b[^>]*\bandroid:name\s*=\s*(?:"([^"]+)"|'([^']+)')"#,
    )?;
    let mut existing: HashSet<(String, String)> = HashSet::new();
    for cap in re_existing.captures_iter(&uncommented) {
        let tag = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let name = cap
            .get(2)
            .or_else(|| cap.get(3))
            .map(|m| m.as_str())
            .unwrap_or("");
        if !tag.is_empty() && !name.is_empty() {
            existing.insert((tag.to_string(), name.to_string()));
        }
    }

    let to_insert: Vec<&ManifestEntry> = entries
        .iter()
        .filter(|e| !existing.contains(&(e.tag.clone(), e.name.clone())))
        .collect();

    let updated = if to_insert.is_empty() {
        cleaned
    } else {
        let mut block = String::new();
        block.push_str(&format!("    {MANIFEST_PERMS_START}{nl}"));
        for item in &to_insert {
            block.push_str(&format!("    {}{nl}", item.xml_line));
        }
        block.push_str(&format!("    {MANIFEST_PERMS_END}{nl}{nl}"));

        let re_app = Regex::new(r#"(?m)^([ \t]*<application\b)"#)?;
        let re_close = Regex::new(r#"(?m)^([ \t]*</manifest>)"#)?;
        if let Some(m) = re_app.find(&cleaned) {
            let mut next = cleaned.clone();
            next.insert_str(m.start(), &block);
            next
        } else if let Some(m) = re_close.find(&cleaned) {
            let mut next = cleaned.clone();
            next.insert_str(m.start(), &block);
            next
        } else {
            cleaned
        }
    };

    if updated != original {
        fs::write(manifest_xml, updated)?;
    }
    Ok(to_insert.len())
}

fn migrate_template_java_packages(
    app_module: &Path,
    new_package: &str,
    old_packages: &[&str],
    log: &mut impl FnMut(String),
) -> Result<usize> {
    if !is_valid_java_package(new_package) {
        log(format!(
            "[提示] 包名「{new_package}」不符合标准 Java 包名格式，跳过模板 Java 类包路径迁移"
        ));
        return Ok(0);
    }

    let java_root = app_module.join("src").join("main").join("java");
    if !java_root.exists() {
        return Ok(0);
    }

    let re_pkg = Regex::new(r#"(?m)^(\s*package\s+)([a-zA-Z_][a-zA-Z0-9_.]*)(\s*;)"#)?;
    let java_files: Vec<PathBuf> = WalkDir::new(&java_root)
        .into_iter()
        .flatten()
        .filter(|e| {
            e.file_type().is_file()
                && e.path()
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
        })
        .map(|e| e.path().to_path_buf())
        .collect();

    let mut migrated = 0usize;

    for file_path in java_files {
        let content = match fs::read_to_string(&file_path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let Some(caps) = re_pkg.captures(&content) else {
            continue;
        };
        let current_pkg = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        if current_pkg.is_empty() {
            continue;
        }

        // 计算目标包名：匹配 old_packages 前缀，或兜底匹配任意 *.wxapi 回调类
        let matched_new_pkg: Option<(String, String)> = old_packages
            .iter()
            .filter(|p| !p.trim().is_empty())
            .find_map(|old_pkg| {
                let old_pkg = old_pkg.trim();
                if current_pkg == old_pkg {
                    Some((old_pkg.to_string(), new_package.to_string()))
                } else if let Some(rest) = current_pkg.strip_prefix(&format!("{old_pkg}.")) {
                    Some((old_pkg.to_string(), format!("{new_package}.{rest}")))
                } else {
                    None
                }
            })
            .or_else(|| {
                if let Some(base) = current_pkg.strip_suffix(".wxapi") {
                    if base != new_package {
                        return Some((base.to_string(), format!("{new_package}.wxapi")));
                    }
                }
                None
            });

        let Some((matched_old_base, target_pkg)) = matched_new_pkg else {
            continue;
        };

        let target_rel_dir = target_pkg.replace('.', "\\");
        let file_name = match file_path.file_name() {
            Some(n) => n.to_os_string(),
            None => continue,
        };
        let target_path = java_root.join(&target_rel_dir).join(&file_name);

        let mut new_content = re_pkg
            .replace(&content, format!("${{1}}{target_pkg}${{3}}"))
            .to_string();
        if matched_old_base != new_package {
            let escaped = regex::escape(&matched_old_base);
            let re_imp = Regex::new(&format!(r#"(?m)^(\s*import\s+){escaped}\."#))?;
            new_content = re_imp
                .replace_all(&new_content, format!("${{1}}{new_package}."))
                .to_string();
        }

        let same_path = target_path == file_path;
        if same_path && new_content == content {
            continue;
        }

        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target_path, new_content)?;

        if !same_path {
            let _ = fs::remove_file(&file_path);
            prune_empty_dirs(file_path.parent(), &java_root);
        }
        migrated += 1;
    }

    Ok(migrated)
}

fn prune_empty_dirs(mut dir: Option<&Path>, stop_root: &Path) {
    while let Some(d) = dir {
        if d == stop_root || !d.starts_with(stop_root) {
            break;
        }
        let is_empty = fs::read_dir(d)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if is_empty {
            let _ = fs::remove_dir(d);
            dir = d.parent();
        } else {
            break;
        }
    }
}

fn update_build_gradle(
    path: &Path,
    package_name: &str,
    version_name: &str,
    version_code: &str,
    abi_preset: AbiPreset,
    signing: &SigningConfig,
    inject_release_signing: bool,
    log: &mut impl FnMut(String),
) -> Result<()> {
    if !path.exists() {
        bail!("未找到 app/build.gradle: {}", path.display());
    }
    let mut content = fs::read_to_string(path)?;

    // 同步替换 AGP 8+ 的 namespace
    if is_valid_java_package(package_name) {
        let re_ns = Regex::new(r#"(?m)^(\s*namespace\s*=?\s*)["'][^"']+["']"#)?;
        if re_ns.is_match(&content) {
            content = re_ns
                .replace(&content, format!(r#"${{1}}"{package_name}""#))
                .to_string();
        }
    }

    let re_app_id = Regex::new(r#"(applicationId\s*=?\s*)["'][^"']+["']"#)?;
    if re_app_id.is_match(&content) {
        content = re_app_id
            .replace(&content, format!(r#"${{1}}"{package_name}""#))
            .to_string();
    }

    // 同步替换 manifestPlaceholders 中的 "apk.applicationId"
    let re_placeholder_id = Regex::new(r#"("apk\.applicationId"\s*:\s*)["'][^"']+["']"#)?;
    if re_placeholder_id.is_match(&content) {
        content = re_placeholder_id
            .replace_all(&content, format!(r#"${{1}}"{package_name}""#))
            .to_string();
    }

    let vc: u32 = version_code
        .trim()
        .parse()
        .context("版本号 (versionCode) 必须是正整数")?;
    let re_vc = Regex::new(r#"(versionCode\s*=?\s*)\d+"#)?;
    if re_vc.is_match(&content) {
        content = re_vc.replace(&content, format!("${{1}}{vc}")).to_string();
    }

    let re_vn = Regex::new(r#"(versionName\s*=?\s*)["'][^"']+["']"#)?;
    if re_vn.is_match(&content) {
        content = re_vn
            .replace(&content, format!(r#"${{1}}"{version_name}""#))
            .to_string();
    }

    // 同步替换 ndk { abiFilters ... } CPU 架构配置
    let abi_list = abi_preset.abi_list();
    let abi_groovy = abi_list
        .iter()
        .map(|a| format!("'{a}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let re_abi = Regex::new(r#"(?m)^(\s*abiFilters\s+)[^\r\n]+"#)?;
    if re_abi.is_match(&content) {
        content = re_abi
            .replace_all(&content, format!("${{1}}{abi_groovy}"))
            .to_string();
    } else if re_vn.is_match(&content) {
        content = re_vn
            .replace(
                &content,
                format!(
                    "${{1}}\"{version_name}\"\n        ndk {{\n            abiFilters {abi_groovy}\n        }}"
                ),
            )
            .to_string();
    }
    log(format!(
        "已配置 CPU 架构 (abiFilters): {}",
        abi_list.join(", ")
    ));

    if !content.contains("checkReleaseBuilds") && content.contains("aaptOptions {") {
        content = content.replace(
            "aaptOptions {",
            "lintOptions {\n        checkReleaseBuilds false\n        abortOnError false\n    }\n    aaptOptions {",
        );
    }

    let marker_start = "// >>> HBX_PACKER_SIGNING_START";
    let marker_end = "// <<< HBX_PACKER_SIGNING_END";
    if let (Some(s), Some(e)) = (content.find(marker_start), content.find(marker_end)) {
        let end_idx = e + marker_end.len();
        content.replace_range(s..end_idx, "");
    }

    if inject_release_signing && !signing.keystore_path.trim().is_empty() {
        let ks = escape_gradle_single_quote(&signing.keystore_path.trim().replace('\\', "/"));
        let sp = escape_gradle_single_quote(&signing.store_password);
        let ka = escape_gradle_single_quote(signing.key_alias.trim());
        // 私钥密码留空则自动沿用证书库密码
        let kp_raw = if signing.key_password.is_empty() {
            &signing.store_password
        } else {
            &signing.key_password
        };
        let kp = escape_gradle_single_quote(kp_raw);

        let signing_snippet = format!(
            r#"
{marker_start}
android {{
    signingConfigs {{
        hbxPackerRelease {{
            storeFile file('{ks}')
            storePassword '{sp}'
            keyAlias '{ka}'
            keyPassword '{kp}'
            v1SigningEnabled true
            v2SigningEnabled true
        }}
    }}
    buildTypes {{
        debug {{
            signingConfig signingConfigs.hbxPackerRelease
        }}
        release {{
            signingConfig signingConfigs.hbxPackerRelease
        }}
    }}
}}
{marker_end}
"#
        );
        content.push_str(&signing_snippet);
        log("已注入自有签名配置到 build.gradle (debug / release 统一签名)".to_string());
    }

    fs::write(path, content)?;
    Ok(())
}

fn escape_gradle_single_quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn replace_app_icons_from_manifest(
    app_module: &Path,
    icons: &[(String, PathBuf)],
    log: &mut impl FnMut(String),
) -> Result<()> {
    let res_dir = app_module.join("src").join("main").join("res");
    let mut replaced = 0usize;

    for (density, src) in icons {
        for prefix in ["drawable", "mipmap"] {
            let dir = res_dir.join(format!("{prefix}-{density}"));
            if !dir.exists() && prefix == "mipmap" {
                continue;
            }
            if !dir.exists() {
                fs::create_dir_all(&dir)?;
            }
            for target_name in ["icon.png", "push.png", "ic_launcher.png"] {
                let target = dir.join(target_name);
                if target.exists() || (prefix == "drawable" && target_name == "icon.png") {
                    fs::copy(src, &target)?;
                    replaced += 1;
                }
            }
        }
    }

    // 同时覆盖默认 res/drawable/icon.png 和 push.png（适配 HBuilder-Integrate-AS / simpleDemo 模板）
    let best_icon = ["xxxhdpi", "xxhdpi", "xhdpi", "hdpi", "mdpi"]
        .iter()
        .find_map(|pref| {
            icons
                .iter()
                .find(|(d, _)| d.eq_ignore_ascii_case(pref))
                .map(|(_, p)| p)
        })
        .or_else(|| icons.first().map(|(_, p)| p));
    if let Some(src) = best_icon {
        let default_drawable = res_dir.join("drawable");
        fs::create_dir_all(&default_drawable)?;
        for target_name in ["icon.png", "push.png"] {
            let target = default_drawable.join(target_name);
            fs::copy(src, &target)?;
            replaced += 1;
        }
    }

    if replaced > 0 {
        log(format!("已从 manifest.json 自动同步 {replaced} 处应用图标"));
    }
    Ok(())
}

fn replace_app_icons_from_single(
    app_module: &Path,
    icon_src: &Path,
    log: &mut impl FnMut(String),
) -> Result<()> {
    let img = image::open(icon_src)
        .with_context(|| format!("读取应用图标失败: {}", icon_src.display()))?;
    let res_dir = app_module.join("src").join("main").join("res");

    let densities = [
        ("drawable", 192u32),
        ("drawable-mdpi", 48u32),
        ("drawable-hdpi", 72),
        ("drawable-xhdpi", 96),
        ("drawable-xxhdpi", 144),
        ("drawable-xxxhdpi", 192),
        ("mipmap-mdpi", 48),
        ("mipmap-hdpi", 72),
        ("mipmap-xhdpi", 96),
        ("mipmap-xxhdpi", 144),
        ("mipmap-xxxhdpi", 192),
    ];

    let mut replaced = 0usize;
    for (folder, size) in densities {
        let dir = res_dir.join(folder);
        if !dir.exists() {
            continue;
        }
        let resized = img.resize_exact(size, size, FilterType::Lanczos3);
        for target_name in ["icon.png", "push.png", "ic_launcher.png"] {
            let target = dir.join(target_name);
            if target.exists() || (folder == "drawable-xxhdpi" && target_name == "icon.png") {
                resized.save(&target)?;
                replaced += 1;
            }
        }
    }

    if replaced == 0 {
        let dir = res_dir.join("drawable-xxhdpi");
        fs::create_dir_all(&dir)?;
        let resized = img.resize_exact(144, 144, FilterType::Lanczos3);
        resized.save(dir.join("icon.png"))?;
        replaced = 1;
    }

    log(format!("已自动缩放并替换 {replaced} 处应用图标资源"));
    Ok(())
}

fn ensure_gradle_properties(template_dir: &Path) -> Result<()> {
    let props_path = template_dir.join("gradle.properties");
    let mut content = if props_path.exists() {
        fs::read_to_string(&props_path).unwrap_or_default()
    } else {
        String::new()
    };

    let mut changed = false;
    if !content.contains("android.overridePathCheck=") {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str("android.overridePathCheck=true\n");
        changed = true;
    }
    if !content.contains("file.encoding=UTF-8") {
        if !content.contains("org.gradle.jvmargs=") {
            content.push_str("org.gradle.jvmargs=-Xmx2048m -Dfile.encoding=UTF-8\n");
            changed = true;
        }
    }

    if changed {
        fs::write(&props_path, content)?;
    }
    Ok(())
}

fn stream_child_output(
    child: &mut std::process::Child,
    log: &mut impl FnMut(String),
) -> Result<()> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (tx, rx) = std::sync::mpsc::channel::<String>();

    let spawn_reader = |stream: Box<dyn std::io::Read + Send>, tx: std::sync::mpsc::Sender<String>| {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        let _ = tx.send(text);
                    }
                    Err(_) => break,
                }
            }
        })
    };

    let t1 = stdout.map(|out| spawn_reader(Box::new(out), tx.clone()));
    let t2 = stderr.map(|err| spawn_reader(Box::new(err), tx.clone()));

    drop(tx);

    for line in rx {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // 过滤 Gradle wrapper 下载时纯 '.' 的进度刷屏行
        if trimmed.len() >= 10 && trimmed.chars().all(|c| c == '.') {
            continue;
        }
        log(trimmed.to_string());
    }

    if let Some(t) = t1 {
        let _ = t.join();
    }
    if let Some(t) = t2 {
        let _ = t.join();
    }
    Ok(())
}

fn find_latest_apk(apk_root: &Path, release: bool) -> Option<PathBuf> {
    let preferred_sub = if release { "release" } else { "debug" };
    let search_dir = if apk_root.join(preferred_sub).exists() {
        apk_root.join(preferred_sub)
    } else {
        apk_root.to_path_buf()
    };

    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = WalkDir::new(search_dir)
        .into_iter()
        .flatten()
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("apk"))
        })
        .filter_map(|e| {
            let mtime = e.metadata().ok()?.modified().ok()?;
            Some((mtime, e.path().to_path_buf()))
        })
        .collect();

    candidates.sort_by_key(|(t, _)| *t);
    candidates.pop().map(|(_, p)| p)
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ' ' => '_',
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncs_version_and_package_across_local_resources() {
        let root = std::env::temp_dir().join(format!(
            "hbx_packer_sync_test_{}",
            Local::now().timestamp_millis()
        ));
        let _ = fs::remove_dir_all(&root);
        let app_module = root.join("app");
        let www_dir = app_module
            .join("src")
            .join("main")
            .join("assets")
            .join("apps")
            .join("__UNI__NEW")
            .join("www");
        let data_dir = app_module.join("src").join("main").join("assets").join("data");
        let java_wx = app_module
            .join("src")
            .join("main")
            .join("java")
            .join("com")
            .join("android")
            .join("HelloH5")
            .join("wxapi");
        fs::create_dir_all(&www_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&java_wx).unwrap();

        // 1. www/manifest.json
        fs::write(
            www_dir.join("manifest.json"),
            r#"{"id":"__UNI__OLD","name":"OldApp","version":{"name":"1.0.0","code":"100"},"plus":{"distribute":{"google":{"abiFilters":["x86"]}}}}"#,
        )
        .unwrap();
        assert!(
            update_www_manifest_json(
                &www_dir,
                "__UNI__NEW",
                "EasyMES",
                "6.9.0",
                "690",
                "uni.UNI3042F00",
                AbiPreset::Arm64Only,
            )
            .unwrap()
        );
        let m: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(www_dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m["id"], "__UNI__NEW");
        assert_eq!(m["name"], "EasyMES");
        assert_eq!(m["version"]["name"], "6.9.0");
        assert_eq!(m["version"]["code"], "690");
        assert_eq!(m["plus"]["distribute"]["google"]["abiFilters"], serde_json::json!(["arm64-v8a"]));

        // 2. dcloud_control.xml
        let ctrl = data_dir.join("dcloud_control.xml");
        fs::write(
            &ctrl,
            r#"<hbuilder><apps><app appid="__UNI__OLD" appver=""/></apps></hbuilder>"#,
        )
        .unwrap();
        update_dcloud_control_xml(&ctrl, "__UNI__NEW", "6.9.0").unwrap();
        let ctrl_txt = fs::read_to_string(&ctrl).unwrap();
        assert!(ctrl_txt.contains(r#"appid="__UNI__NEW""#));
        assert!(ctrl_txt.contains(r#"appver="6.9.0""#));

        // 3. app/build.gradle
        let gradle = app_module.join("build.gradle");
        fs::write(
            &gradle,
            "android {\n    namespace 'com.android.HelloH5'\n    defaultConfig {\n        applicationId \"com.android.HelloH5\"\n        versionCode 1\n        versionName \"1.0\"\n        ndk {\n            abiFilters 'x86', 'armeabi-v7a', 'arm64-v8a'\n        }\n        manifestPlaceholders = [\n            \"apk.applicationId\": \"com.android.HelloH5\"\n        ]\n    }\n}\n",
        )
        .unwrap();
        let old_ns = read_gradle_namespace(&gradle);
        assert_eq!(old_ns.as_deref(), Some("com.android.HelloH5"));
        let mut logs = Vec::new();
        update_build_gradle(
            &gradle,
            "uni.UNI3042F00",
            "6.9.0",
            "690",
            AbiPreset::Arm64Only,
            &SigningConfig::default(),
            false,
            &mut |s| logs.push(s),
        )
        .unwrap();
        let gradle_txt = fs::read_to_string(&gradle).unwrap();
        assert!(gradle_txt.contains(r#"namespace "uni.UNI3042F00""#));
        assert!(gradle_txt.contains(r#"applicationId "uni.UNI3042F00""#));
        assert!(gradle_txt.contains(r#""apk.applicationId": "uni.UNI3042F00""#));
        assert!(gradle_txt.contains("versionCode 690"));
        assert!(gradle_txt.contains(r#"versionName "6.9.0""#));
        assert!(gradle_txt.contains("abiFilters 'arm64-v8a'"));
        assert!(!gradle_txt.contains("'x86'"));

        // 4. AndroidManifest.xml
        let manifest_xml = app_module.join("src").join("main").join("AndroidManifest.xml");
        fs::write(
            &manifest_xml,
            r#"<manifest package="com.android.HelloH5" android:versionCode="1" android:versionName="1.0"><uses-permission android:name="com.HBuilder.integrate.permission.MIPUSH_RECEIVE"/><application android:debuggable="true"></application></manifest>"#,
        )
        .unwrap();
        assert!(
            update_manifest_metadata(
                &manifest_xml,
                "uni.UNI3042F00",
                "6.9.0",
                "690",
                &["com.android.HelloH5", "com.HBuilder.integrate"],
                true,
            )
            .unwrap()
        );
        let mf_txt = fs::read_to_string(&manifest_xml).unwrap();
        assert!(mf_txt.contains(r#"package="uni.UNI3042F00""#));
        assert!(mf_txt.contains(r#"android:versionCode="690""#));
        assert!(mf_txt.contains(r#"android:versionName="6.9.0""#));
        assert!(mf_txt.contains(r#"uni.UNI3042F00.permission.MIPUSH_RECEIVE"#));
        assert!(!mf_txt.contains("com.HBuilder.integrate"));
        assert!(!mf_txt.contains("com.android.HelloH5"));
        assert!(!mf_txt.contains("android:debuggable"));

        // 5. Java wxapi package migration
        fs::write(
            java_wx.join("WXEntryActivity.java"),
            "package com.android.HelloH5.wxapi;\npublic class WXEntryActivity {}\n",
        )
        .unwrap();
        let moved = migrate_template_java_packages(
            &app_module,
            "uni.UNI3042F00",
            &["com.android.HelloH5", "com.HBuilder.integrate"],
            &mut |s| logs.push(s),
        )
        .unwrap();
        assert_eq!(moved, 1);
        let new_java = app_module
            .join("src")
            .join("main")
            .join("java")
            .join("uni")
            .join("UNI3042F00")
            .join("wxapi")
            .join("WXEntryActivity.java");
        assert!(new_java.exists());
        assert!(!java_wx.exists());
        let new_java_txt = fs::read_to_string(&new_java).unwrap();
        assert!(new_java_txt.contains("package uni.UNI3042F00.wxapi;"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn collects_and_syncs_manifest_permissions_idempotently() {
        let root = std::env::temp_dir().join(format!(
            "hbx_packer_perms_test_{}_{}",
            std::process::id(),
            Local::now().timestamp_millis()
        ));
        let proj = root.join("proj");
        let www = root.join("www");
        let plugin_dir = www.join("nativeplugins").join("demo-plugin");
        fs::create_dir_all(proj.join("src")).unwrap();
        fs::create_dir_all(&plugin_dir).unwrap();

        fs::write(
            www.join("manifest.json"),
            r#"{
                "permissions": {
                    "Barcode": {},
                    "Bluetooth": {},
                    "Fingerprint": {}
                },
                "plus": {
                    "distribute": {
                        "google": {
                            "permissions": [
                                "<uses-permission android:name=\"android.permission.CAMERA\"/>",
                                "<uses-feature android:name=\"android.hardware.camera\"/>",
                                "<uses-permission android:name=\"android.permission.BLUETOOTH\"/>",
                                "<uses-permission android:name=\"android.permission.BLUETOOTH_SCAN\" android:usesPermissionFlags=\"neverForLocation\"/>"
                            ]
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        fs::write(
            plugin_dir.join("package.json"),
            r#"{
                "_dp_nativeplugin": {
                    "android": {
                        "permissions": [
                            " <uses-permission android:name='android.permission.READ_EXTERNAL_STORAGE'/> ",
                            "<uses-permission android:name='android.permission.CAMERA'/>"
                        ]
                    }
                }
            }"#,
        )
        .unwrap();

        let entries = collect_manifest_permissions(&proj, &www).unwrap();
        assert!(entries.iter().any(|e| e.name == "android.permission.CAMERA"));
        assert!(entries.iter().any(|e| e.name == "android.permission.FLASHLIGHT"));
        assert!(entries.iter().any(|e| e.name == "android.permission.BLUETOOTH_CONNECT"));
        assert!(entries.iter().any(|e| e.name == "android.permission.USE_FINGERPRINT"));
        assert!(entries.iter().any(|e| e.name == "android.permission.READ_EXTERNAL_STORAGE"));
        // 显式声明带额外属性时应优先保留
        let scan_entry = entries
            .iter()
            .find(|e| e.name == "android.permission.BLUETOOTH_SCAN")
            .unwrap();
        assert!(scan_entry.xml_line.contains(r#"android:usesPermissionFlags="neverForLocation""#));
        // CAMERA 不重复
        assert_eq!(
            entries
                .iter()
                .filter(|e| e.tag == "uses-permission" && e.name == "android.permission.CAMERA")
                .count(),
            1
        );

        let manifest_xml = root.join("AndroidManifest.xml");
        fs::write(
            &manifest_xml,
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\r\n    <uses-permission android:name=\"android.permission.INTERNET\" />\r\n    <!-- <uses-permission android:name=\"android.permission.CAMERA\" /> -->\r\n    <application android:label=\"Demo\">\r\n    </application>\r\n</manifest>",
        )
        .unwrap();

        let synced = sync_manifest_permissions(&manifest_xml, &entries).unwrap();
        assert!(synced >= 8);
        let xml1 = fs::read_to_string(&manifest_xml).unwrap();
        assert!(xml1.contains(MANIFEST_PERMS_START));
        assert!(xml1.contains(r#"<uses-permission android:name="android.permission.CAMERA" />"#));
        assert!(xml1.contains(r#"<uses-permission android:name="android.permission.BLUETOOTH_CONNECT" />"#));
        assert!(xml1.contains(r#"<uses-feature android:name="android.hardware.camera" />"#));
        assert!(xml1.find(MANIFEST_PERMS_END).unwrap() < xml1.find("<application").unwrap());

        // 幂等再执行一次，不应产生重复区块
        sync_manifest_permissions(&manifest_xml, &entries).unwrap();
        let xml2 = fs::read_to_string(&manifest_xml).unwrap();
        assert_eq!(xml1, xml2);

        // 切换项目权限后应替换旧权限而非累加
        let only_vibrate = vec![parse_manifest_permission_entry(
            r#"<uses-permission android:name="android.permission.VIBRATE" />"#,
        )
        .unwrap()];
        sync_manifest_permissions(&manifest_xml, &only_vibrate).unwrap();
        let xml3 = fs::read_to_string(&manifest_xml).unwrap();
        assert!(xml3.contains(r#"<uses-permission android:name="android.permission.VIBRATE" />"#));
        assert!(!xml3.contains(r#"<uses-permission android:name="android.permission.BLUETOOTH_CONNECT" />"#));

        let _ = fs::remove_dir_all(&root);
    }
}
