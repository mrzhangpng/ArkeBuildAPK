use crate::config::{
    CertMode, GlobalSettings, ManifestInfo, PackageType, ProjectProfile, ResourceSourceMode,
    SigningConfig,
};
use crate::env_check::{
    EnvStatus, copy_dir_recursive, find_app_module_dir, hidden_command, write_local_properties,
};
use anyhow::{Context, Result, bail};
use chrono::Local;
use image::imageops::FilterType;
use regex::Regex;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use walkdir::WalkDir;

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

    // 1. 校验编译与签名环境（提前到最开始，避免浪费时间编译后才因密码错误失败）
    if action == PackAction::BuildApk {
        if env.jdk_path.is_none() {
            bail!("未检测到 JDK，无法执行 Gradle 编译");
        }
        if env.sdk_path.is_none() {
            bail!("未检测到 Android SDK，无法执行 Gradle 编译");
        }
        if is_release {
            validate_signing(&profile.signing)?;
            verify_keystore_signing(env, &profile.signing, &mut log)?;
        }
    }

    // 2. 读取项目 manifest.json / manifest.config.ts
    let project_dir = PathBuf::from(profile.project_dir.trim());
    let manifest = ManifestInfo::load_from_project(&project_dir);

    // 2. 校验内置模板工程
    let template_dir = PathBuf::from(global.template_project_path.trim());
    let app_module = find_app_module_dir(&template_dir).with_context(|| {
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

    // 6. 替换 assets/apps/<AppID>/www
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

    // 7. 更新 assets/data/dcloud_control.xml
    let control_xml = app_module
        .join("src")
        .join("main")
        .join("assets")
        .join("data")
        .join("dcloud_control.xml");
    update_dcloud_control_xml(&control_xml, &app_id)?;
    log(format!("已更新 dcloud_control.xml -> appid={app_id}"));

    // 8. 更新 strings.xml (app_name)
    let strings_xml = app_module
        .join("src")
        .join("main")
        .join("res")
        .join("values")
        .join("strings.xml");
    update_strings_xml(&strings_xml, &app_name)?;

    // 9. 更新 AndroidManifest.xml (dcloud_appkey)
    let manifest_xml = app_module.join("src").join("main").join("AndroidManifest.xml");
    if !profile.dcloud_appkey.trim().is_empty() {
        update_manifest_appkey(&manifest_xml, profile.dcloud_appkey.trim())?;
        log("已更新 AndroidManifest.xml 中的 dcloud_appkey".to_string());
    }

    // 10. 更新 app/build.gradle (applicationId / versionCode / versionName / signingConfigs)
    let build_gradle = app_module.join("build.gradle");
    update_build_gradle(
        &build_gradle,
        &package_name,
        &version_name,
        &version_code,
        &profile.signing,
        is_release,
        &mut log,
    )?;

    // 11. 替换应用图标：优先手动覆盖，其次自动使用 manifest.json 中配置的 Android 图标
    if !profile.override_icon_path.trim().is_empty() {
        let icon_src = PathBuf::from(profile.override_icon_path.trim());
        if icon_src.exists() {
            replace_app_icons_from_single(&app_module, &icon_src, &mut log)?;
        }
    } else if !manifest.android_icons.is_empty() {
        replace_app_icons_from_manifest(&app_module, &manifest.android_icons, &mut log)?;
    }

    // 12. 可选：替换开屏启动图
    if !profile.override_splash_path.trim().is_empty() {
        let splash_src = PathBuf::from(profile.override_splash_path.trim());
        if splash_src.exists() {
            replace_splash_image(&app_module, &splash_src, &mut log)?;
        }
    }

    if action == PackAction::SyncOnly {
        log("========== 资源与配置同步完成 ==========".to_string());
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
    log("========== 打包全部完成 ==========".to_string());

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
    for line in cert_detail.lines() {
        let t = line.trim();
        if t.starts_with("MD5:") || t.starts_with("SHA1:") || t.starts_with("SHA256:") {
            fingerprints.push(t.to_string());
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

fn update_dcloud_control_xml(path: &Path, app_id: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        let content = fs::read_to_string(path)?;
        let re = Regex::new(r#"appid="[^"]*""#)?;
        let updated = if re.is_match(&content) {
            re.replace_all(&content, format!(r#"appid="{app_id}""#))
                .to_string()
        } else {
            default_dcloud_control_xml(app_id)
        };
        fs::write(path, updated)?;
    } else {
        fs::write(path, default_dcloud_control_xml(app_id))?;
    }
    Ok(())
}

fn default_dcloud_control_xml(app_id: &str) -> String {
    format!(
        r#"<hbuilder version="1.9.9.81900">
    <apps>
        <app appid="{app_id}" appver=""/>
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

fn update_manifest_appkey(path: &Path, appkey: &str) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(path)?;
    let re = Regex::new(
        r#"(<meta-data\s+android:name="dcloud_appkey"\s+android:value=")[^"]*(")"#,
    )?;
    let updated = if re.is_match(&content) {
        re.replace(&content, format!("${{1}}{appkey}${{2}}"))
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

fn update_build_gradle(
    path: &Path,
    package_name: &str,
    version_name: &str,
    version_code: &str,
    signing: &SigningConfig,
    inject_release_signing: bool,
    log: &mut impl FnMut(String),
) -> Result<()> {
    if !path.exists() {
        bail!("未找到 app/build.gradle: {}", path.display());
    }
    let mut content = fs::read_to_string(path)?;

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
        release {{
            signingConfig signingConfigs.hbxPackerRelease
        }}
    }}
}}
{marker_end}
"#
        );
        content.push_str(&signing_snippet);
        log("已注入 Release 签名配置到 build.gradle".to_string());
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

fn replace_splash_image(
    app_module: &Path,
    splash_src: &Path,
    log: &mut impl FnMut(String),
) -> Result<()> {
    let res_dir = app_module.join("src").join("main").join("res");
    let mut replaced = 0usize;
    for folder in ["drawable-xxhdpi", "drawable-xhdpi", "drawable"] {
        let dir = res_dir.join(folder);
        let target = dir.join("splash.png");
        if target.exists() {
            if let Ok(img) = image::open(splash_src) {
                img.save(&target)?;
            } else {
                fs::copy(splash_src, &target)?;
            }
            replaced += 1;
        }
    }
    if replaced == 0 {
        let dir = res_dir.join("drawable-xxhdpi");
        fs::create_dir_all(&dir)?;
        if let Ok(img) = image::open(splash_src) {
            img.save(dir.join("splash.png"))?;
        } else {
            fs::copy(splash_src, dir.join("splash.png"))?;
        }
        replaced = 1;
    }
    log(format!("已替换 {replaced} 处开屏启动图 (splash.png)"));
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
