use crate::changelog::{APP_NAME, APP_VERSION, CURRENT_RELEASE, GITHUB_REPO_URL};
use crate::config::{
    AbiPreset, AppConfig, CertMode, ManifestInfo, PackageType, ProjectProfile, ResourceSourceMode,
    app_base_dir, normalize_path,
};
use crate::env_check::{EnvStatus, detect_environment, init_template_from_offline_sdk};
use crate::packer::{
    PackAction, format_duration, generate_keystore, run_pack, verify_keystore_signing,
};
use crate::updater::{
    RemoteRelease, UpdateCheckResult, UpdateEvent, apply_update_and_restart, check_latest_release,
    download_release_asset, format_bytes, parse_release_body_lines,
};
use chrono::Local;
use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, FontWeight, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window, div, img, prelude::*, px, rgb, rgba,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::{Disableable, IndexPath, Sizable, h_flex, v_flex};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

enum WorkerEvent {
    Log(String),
    EnvRefreshed(EnvStatus),
    KeystoreGenerated {
        path: String,
        alias: String,
        password: String,
    },
    Done {
        ok: bool,
        summary: String,
        open_apk_path: Option<PathBuf>,
    },
}

pub struct PackerApp {
    config: AppConfig,
    env_status: EnvStatus,
    env_checked: bool,
    manifest_info: ManifestInfo,

    // 折叠区状态
    show_env_settings: bool,
    show_advanced_override: bool,
    // 更新内容弹窗 & 在线更新状态
    show_changelog_modal: bool,
    update_checking: bool,
    update_downloading: bool,
    update_downloaded: u64,
    update_total: u64,
    update_status_text: Option<String>,
    available_update: Option<RemoteRelease>,
    update_rx: Option<Receiver<UpdateEvent>>,

    // 单选 / 下拉状态（与 HBuilderX 打包弹窗一致）
    cert_mode: CertMode,
    package_type: PackageType,
    resource_source_mode: ResourceSourceMode,
    abi_preset: AbiPreset,
    abi_select: Entity<SelectState<Vec<&'static str>>>,
    _subscriptions: Vec<Subscription>,

    // 任务状态
    is_busy: bool,
    dialog_open: bool,
    task_started_at: Option<Instant>,
    status_message: String,
    logs: Vec<String>,
    worker_rx: Option<Receiver<WorkerEvent>>,

    // 离线环境设置输入框（折叠区）
    offline_sdk_input: Entity<InputState>,
    template_dir_input: Entity<InputState>,
    output_dir_input: Entity<InputState>,
    jdk_path_input: Entity<InputState>,
    android_sdk_input: Entity<InputState>,

    // 主界面核心输入框（对标 HBuilderX Android 设置）
    project_dir_input: Entity<InputState>,
    package_name_input: Entity<InputState>,
    dcloud_appkey_input: Entity<InputState>,
    keystore_path_input: Entity<InputState>,
    store_password_input: Entity<InputState>,
    key_alias_input: Entity<InputState>,
    key_password_input: Entity<InputState>,

    // 高级覆盖输入框（默认折叠）
    custom_resource_dir_input: Entity<InputState>,
    frontend_cmd_input: Entity<InputState>,
    override_app_name_input: Entity<InputState>,
    override_version_name_input: Entity<InputState>,
    override_version_code_input: Entity<InputState>,
    override_icon_input: Entity<InputState>,
    override_splash_input: Entity<InputState>,
}

impl PackerApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut config = AppConfig::load();
        let shortcut_notice = crate::shortcut::ensure_desktop_shortcut_on_first_run(&mut config);
        // 不在主线程同步跑外部命令（java -version / where.exe），避免窗口启动白屏卡顿
        let env_status = EnvStatus::default();
        let profile = config.active_profile().clone();
        let manifest_info =
            ManifestInfo::load_from_project(&PathBuf::from(profile.project_dir.trim()));

        let make_input = |val: &str, placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let val = val.to_string();
            let placeholder = placeholder.to_string();
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                if !val.is_empty() {
                    state.set_value(val, window, cx);
                }
                state
            })
        };

        let make_password =
            |val: &str, placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
                let val = val.to_string();
                let placeholder = placeholder.to_string();
                cx.new(|cx| {
                    let mut state = InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(true);
                    if !val.is_empty() {
                        state.set_value(val, window, cx);
                    }
                    state
                })
            };

        let offline_sdk_input = make_input(
            &config.global.offline_sdk_path,
            "选择 DCloud Android 离线 SDK 解压目录（首次初始化用）",
            window,
            cx,
        );
        let template_dir_input = make_input(
            &config.global.template_project_path,
            "内置 Android 模板工程目录",
            window,
            cx,
        );
        let output_dir_input = make_input(
            &config.global.output_dir,
            "APK 输出目录",
            window,
            cx,
        );
        let jdk_path_input = make_input(&config.global.jdk_path, "留空自动检测本机 JDK", window, cx);
        let android_sdk_input = make_input(
            &config.global.android_sdk_path,
            "留空自动检测本机 Android SDK",
            window,
            cx,
        );

        let project_dir_input = make_input(
            &profile.project_dir,
            "选择 uni-app / unibest 项目目录（自动读取 manifest.json）",
            window,
            cx,
        );
        let package_name_input = make_input(
            &profile.package_name,
            "例如：uni.UNI3042F00",
            window,
            cx,
        );
        let dcloud_appkey_input = make_input(
            &profile.dcloud_appkey,
            "DCloud 开发者中心离线打包 AppKey（离线打包必填，一次配置永久记住）",
            window,
            cx,
        );
        let keystore_path_input = make_input(
            &profile.signing.keystore_path,
            "选择 .keystore / .jks 证书文件，或点击一键生成",
            window,
            cx,
        );
        let store_password_input = make_password(
            &profile.signing.store_password,
            "请输入证书库密码",
            window,
            cx,
        );
        let key_alias_input = make_input(
            &profile.signing.key_alias,
            "例如：my_app_key",
            window,
            cx,
        );
        let key_password_input = make_password(
            &profile.signing.key_password,
            "留空则默认与证书库密码相同",
            window,
            cx,
        );

        let custom_resource_dir_input = make_input(
            &profile.custom_resource_dir,
            "留空自动从项目 dist/build/app 或 unpackage/resources 获取",
            window,
            cx,
        );
        let frontend_cmd_input = make_input(
            &profile.frontend_build_cmd,
            "留空自动识别（如 pnpm build:app）",
            window,
            cx,
        );
        let override_app_name_input = make_input(
            &profile.override_app_name,
            "留空自动使用 manifest.json 的 name",
            window,
            cx,
        );
        let init_ver_name = if !profile.override_version_name.is_empty() {
            profile.override_version_name.clone()
        } else {
            manifest_info.version_name.clone()
        };
        let init_ver_code = if !profile.override_version_code.is_empty() {
            profile.override_version_code.clone()
        } else {
            manifest_info.version_code.clone()
        };
        let override_version_name_input = make_input(
            &init_ver_name,
            "如 6.7.0",
            window,
            cx,
        );
        let override_version_code_input = make_input(
            &init_ver_code,
            "如 670",
            window,
            cx,
        );
        let override_icon_input = make_input(
            &profile.override_icon_path,
            "留空自动使用 manifest.json 配置的多分辨率图标",
            window,
            cx,
        );
        let override_splash_input = make_input(
            &profile.override_splash_path,
            "留空自动生成白底+图标/名称通用开屏图（支持 PNG/JPG/.9.png）",
            window,
            cx,
        );

        let mut initial_logs = Vec::new();
        if let Some(msg) = shortcut_notice {
            initial_logs.push(format!("[{}] {}", Local::now().format("%H:%M:%S"), msg));
        }
        initial_logs.push(format!(
            "[{}] 界面已就绪，正在后台检测 JDK / Android SDK / 模板工程...",
            Local::now().format("%H:%M:%S")
        ));
        if manifest_info.found {
            initial_logs.push(format!(
                "[{}] 已自动加载项目 manifest -> {}",
                Local::now().format("%H:%M:%S"),
                manifest_info.summary_badge()
            ));
        }

        let abi_labels: Vec<&'static str> = AbiPreset::ALL.iter().map(|p| p.label()).collect();
        let abi_select = cx.new(|cx| {
            SelectState::new(
                abi_labels,
                Some(IndexPath::default().row(profile.abi_preset.index())),
                window,
                cx,
            )
        });
        let abi_sub = cx.subscribe_in(
            &abi_select,
            window,
            |this, _, event: &SelectEvent<Vec<&'static str>>, _, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    this.abi_preset = AbiPreset::from_label(label);
                    this.sync_inputs_to_config(cx);
                    let _ = this.config.save();
                    cx.notify();
                }
            },
        );

        let show_changelog_modal =
            config.last_seen_changelog_version.trim() != CURRENT_RELEASE.version;

        let mut app = Self {
            cert_mode: profile.signing.cert_mode,
            package_type: profile.package_type,
            resource_source_mode: profile.resource_source_mode,
            abi_preset: profile.abi_preset,
            abi_select,
            _subscriptions: vec![abi_sub],
            config,
            env_status,
            env_checked: false,
            manifest_info,
            show_env_settings: false,
            show_advanced_override: false,
            show_changelog_modal,
            update_checking: false,
            update_downloading: false,
            update_downloaded: 0,
            update_total: 0,
            update_status_text: None,
            available_update: None,
            update_rx: None,
            is_busy: false,
            dialog_open: false,
            task_started_at: None,
            status_message: "检测环境中...".to_string(),
            logs: initial_logs,
            worker_rx: None,
            offline_sdk_input,
            template_dir_input,
            output_dir_input,
            jdk_path_input,
            android_sdk_input,
            project_dir_input,
            package_name_input,
            dcloud_appkey_input,
            keystore_path_input,
            store_password_input,
            key_alias_input,
            key_password_input,
            custom_resource_dir_input,
            frontend_cmd_input,
            override_app_name_input,
            override_version_name_input,
            override_version_code_input,
            override_icon_input,
            override_splash_input,
        };
        app.spawn_async_env_check(window, cx);
        app.start_update_check(false, window, cx);
        app
    }

    fn spawn_async_env_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let global = self.config.global.clone();
        let (tx, rx) = mpsc::channel::<EnvStatus>();
        std::thread::spawn(move || {
            let status = detect_environment(&global);
            let _ = tx.send(status);
        });

        let weak_self = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                    if let Ok(env) = rx.try_recv() {
                        let _ = cx.update(|_window, cx| {
                            if let Some(entity) = weak_self.upgrade() {
                                entity.update(cx, |this, cx| {
                                    let summary = env.summary_text();
                                    let ready = env.template_ready;
                                    this.env_status = env;
                                    this.env_checked = true;
                                    if !this.is_busy {
                                        this.status_message = "就绪".to_string();
                                    }
                                    this.append_log(format!("环境检测完成 -> {summary}"));
                                    if !ready {
                                        this.append_log("提示: 尚未初始化 DCloud Android 离线模板，请点击上方黄色引导条选择离线 SDK 压缩包(.zip)或解压目录一键初始化。");
                                    }
                                    cx.notify();
                                });
                            }
                        });
                        break;
                    }
                }
            })
            .detach();
    }

    fn append_log(&mut self, msg: impl Into<String>) {
        let ts = Local::now().format("%H:%M:%S");
        self.logs.push(format!("[{ts}] {}", msg.into()));
        if self.logs.len() > 2000 {
            let drain = self.logs.len() - 2000;
            self.logs.drain(0..drain);
        }
    }

    fn sync_inputs_to_config(&mut self, cx: &App) {
        self.config.global.offline_sdk_path = self.offline_sdk_input.read(cx).value().to_string();
        self.config.global.template_project_path =
            self.template_dir_input.read(cx).value().to_string();
        self.config.global.output_dir = self.output_dir_input.read(cx).value().to_string();
        self.config.global.jdk_path = self.jdk_path_input.read(cx).value().to_string();
        self.config.global.android_sdk_path = self.android_sdk_input.read(cx).value().to_string();

        let p = self.config.active_profile_mut();
        p.project_dir = self.project_dir_input.read(cx).value().to_string();
        p.package_name = self.package_name_input.read(cx).value().to_string();
        p.dcloud_appkey = self.dcloud_appkey_input.read(cx).value().to_string();
        p.package_type = self.package_type;
        p.resource_source_mode = self.resource_source_mode;
        p.abi_preset = self.abi_preset;

        p.signing.cert_mode = self.cert_mode;
        p.signing.keystore_path = self.keystore_path_input.read(cx).value().to_string();
        p.signing.store_password = self.store_password_input.read(cx).value().to_string();
        p.signing.key_alias = self.key_alias_input.read(cx).value().to_string();
        p.signing.key_password = self.key_password_input.read(cx).value().to_string();

        p.custom_resource_dir = self.custom_resource_dir_input.read(cx).value().to_string();
        p.frontend_build_cmd = self.frontend_cmd_input.read(cx).value().to_string();
        p.override_app_name = self.override_app_name_input.read(cx).value().to_string();
        p.override_version_name = self.override_version_name_input.read(cx).value().to_string();
        p.override_version_code = self.override_version_code_input.read(cx).value().to_string();
        p.override_icon_path = self.override_icon_input.read(cx).value().to_string();
        p.override_splash_path = self.override_splash_input.read(cx).value().to_string();

        if self.manifest_info.found && !self.manifest_info.app_name.is_empty() {
            p.name = self.manifest_info.app_name.clone();
        }
    }

    fn load_active_profile_to_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.config.active_profile().clone();
        self.cert_mode = p.signing.cert_mode;
        self.package_type = p.package_type;
        self.resource_source_mode = p.resource_source_mode;
        self.abi_preset = p.abi_preset;
        self.abi_select.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::default().row(p.abi_preset.index())), window, cx);
        });
        self.manifest_info = ManifestInfo::load_from_project(&PathBuf::from(p.project_dir.trim()));

        let set_val = |entity: &Entity<InputState>, val: String, window: &mut Window, cx: &mut Context<Self>| {
            entity.update(cx, |s, cx| s.set_value(val, window, cx));
        };

        set_val(&self.project_dir_input, p.project_dir, window, cx);
        set_val(&self.package_name_input, p.package_name, window, cx);
        set_val(&self.dcloud_appkey_input, p.dcloud_appkey, window, cx);
        set_val(&self.keystore_path_input, p.signing.keystore_path, window, cx);
        set_val(&self.store_password_input, p.signing.store_password, window, cx);
        set_val(&self.key_alias_input, p.signing.key_alias, window, cx);
        set_val(&self.key_password_input, p.signing.key_password, window, cx);

        set_val(&self.custom_resource_dir_input, p.custom_resource_dir, window, cx);
        set_val(&self.frontend_cmd_input, p.frontend_build_cmd, window, cx);
        set_val(&self.override_app_name_input, p.override_app_name, window, cx);
        let vn = if !p.override_version_name.is_empty() {
            p.override_version_name
        } else {
            self.manifest_info.version_name.clone()
        };
        let vc = if !p.override_version_code.is_empty() {
            p.override_version_code
        } else {
            self.manifest_info.version_code.clone()
        };
        set_val(&self.override_version_name_input, vn, window, cx);
        set_val(&self.override_version_code_input, vc, window, cx);
        set_val(&self.override_icon_input, p.override_icon_path, window, cx);
        set_val(&self.override_splash_input, p.override_splash_path, window, cx);
    }

    fn reload_manifest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.project_dir_input.read(cx).value().to_string();
        let info = ManifestInfo::load_from_project(&PathBuf::from(dir.trim()));
        if info.found {
            let current_pkg = self.package_name_input.read(cx).value().trim().to_string();
            if current_pkg.is_empty() && !info.default_package_name.is_empty() {
                let pkg = info.default_package_name.clone();
                self.package_name_input
                    .update(cx, |s, cx| s.set_value(pkg, window, cx));
            }
            if !info.version_name.is_empty() {
                let vn = info.version_name.clone();
                self.override_version_name_input
                    .update(cx, |s, cx| s.set_value(vn, window, cx));
            }
            if !info.version_code.is_empty() {
                let vc = info.version_code.clone();
                self.override_version_code_input
                    .update(cx, |s, cx| s.set_value(vc, window, cx));
            }
            self.append_log(format!("已读取项目配置 -> {}", info.summary_badge()));
        } else {
            self.append_log("未在该目录中找到 manifest.config.ts 或 manifest.json");
        }
        self.manifest_info = info;
        self.sync_inputs_to_config(cx);
        let _ = self.config.save();
        cx.notify();
    }

    fn save_version_to_project(&mut self, cx: &mut Context<Self>) {
        self.sync_inputs_to_config(cx);
        let dir = PathBuf::from(self.project_dir_input.read(cx).value().trim());
        let vn = self.override_version_name_input.read(cx).value().trim().to_string();
        let vc = self.override_version_code_input.read(cx).value().trim().to_string();
        match ManifestInfo::write_version_to_project(&dir, &vn, &vc) {
            Ok(files) if !files.is_empty() => {
                self.manifest_info = ManifestInfo::load_from_project(&dir);
                let _ = self.config.save();
                self.status_message = format!("已写回版本 v{vn} ({vc})");
                self.append_log(format!(
                    "已将版本号 v{vn} ({vc}) 写回项目文件: {}",
                    files.join(", ")
                ));
            }
            Ok(_) => {
                self.append_log("版本号与项目文件一致，无需修改。");
            }
            Err(e) => {
                self.status_message = format!("写入版本失败: {e}");
                self.append_log(format!("[失败] 写入版本号失败: {e:#}"));
            }
        }
        cx.notify();
    }

    fn switch_profile(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.config.profiles.len() || idx == self.config.active_profile_index {
            return;
        }
        self.sync_inputs_to_config(cx);
        self.config.active_profile_index = idx;
        let _ = self.config.save();
        self.load_active_profile_to_inputs(window, cx);
        self.append_log(format!("已切换预设: {}", self.config.active_profile().name));
        cx.notify();
    }

    fn add_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_inputs_to_config(cx);
        let new_idx = self.config.profiles.len() + 1;
        let mut p = ProjectProfile::default();
        p.name = format!("项目{new_idx}");
        self.config.profiles.push(p);
        self.config.active_profile_index = self.config.profiles.len() - 1;
        let _ = self.config.save();
        self.load_active_profile_to_inputs(window, cx);
        self.append_log(format!("已新建项目配置: 项目{new_idx}"));
        cx.notify();
    }

    fn refresh_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_inputs_to_config(cx);
        let _ = self.config.save();
        self.env_checked = false;
        self.status_message = "检测环境中...".to_string();
        self.spawn_async_env_check(window, cx);
        cx.notify();
    }

    fn spawn_external_dialog(
        &mut self,
        args: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: impl FnOnce(&mut Self, Option<PathBuf>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;

        let (tx, rx) = mpsc::channel::<Result<Option<PathBuf>, String>>();
        std::thread::spawn(move || {
            let res = (|| -> Result<Option<PathBuf>, String> {
                let exe = std::env::current_exe()
                    .map_err(|e| format!("无法获取当前程序路径: {e}"))?;
                let mut cmd = Command::new(exe);
                cmd.args(&args);
                #[cfg(windows)]
                {
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }
                let output = cmd
                    .output()
                    .map_err(|e| format!("启动文件选择窗口进程失败: {e}"))?;
                if !output.status.success() {
                    return Err(format!(
                        "文件选择窗口异常退出 (code={:?})",
                        output.status.code()
                    ));
                }
                let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if raw.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(PathBuf::from(raw)))
                }
            })();
            let _ = tx.send(res);
        });

        let weak_self = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                    if let Ok(res) = rx.try_recv() {
                        let _ = cx.update(|window, cx| {
                            if let Some(entity) = weak_self.upgrade() {
                                entity.update(cx, |this, cx| {
                                    this.dialog_open = false;
                                    match res {
                                        Ok(picked) => on_done(this, picked, window, cx),
                                        Err(err) => {
                                            this.append_log(format!("[警告] {err}"));
                                            cx.notify();
                                        }
                                    }
                                });
                            }
                        });
                        break;
                    }
                }
            })
            .detach();
    }

    fn pick_sdk_zip_and_init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let initial_dir = existing_dir_hint(&self.offline_sdk_input.read(cx).value())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let args = vec![
            "--dialog-pick-file".to_string(),
            "DCloud Android 离线 SDK 压缩包".to_string(),
            "zip".to_string(),
            initial_dir,
        ];
        self.spawn_external_dialog(args, window, cx, |this, picked, window, cx| {
            if let Some(zip_file) = picked {
                let path_str = normalize_path(&zip_file);
                this.offline_sdk_input
                    .update(cx, |s, cx| s.set_value(path_str, window, cx));
                this.trigger_init_template(window, cx);
            }
        });
    }

    fn pick_sdk_folder_and_init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let initial_dir = existing_dir_hint(&self.offline_sdk_input.read(cx).value())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let args = vec!["--dialog-pick-folder".to_string(), initial_dir];
        self.spawn_external_dialog(args, window, cx, |this, picked, window, cx| {
            if let Some(folder) = picked {
                let path_str = normalize_path(&folder);
                this.offline_sdk_input
                    .update(cx, |s, cx| s.set_value(path_str, window, cx));
                this.trigger_init_template(window, cx);
            }
        });
    }

    fn start_worker_poller(
        &mut self,
        rx: Receiver<WorkerEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.worker_rx = Some(rx);
        self.is_busy = true;
        self.task_started_at = Some(Instant::now());
        cx.notify();

        let weak_self = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let mut last_elapsed_sec = u64::MAX;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;

                    let mut finished = false;
                    let updated = cx.update(|window, cx| {
                        let Some(entity) = weak_self.upgrade() else {
                            finished = true;
                            return;
                        };
                        entity.update(cx, |this, cx| {
                            let mut pending = Vec::new();
                            if let Some(rx) = &this.worker_rx {
                                while let Ok(ev) = rx.try_recv() {
                                    pending.push(ev);
                                }
                            }
                            if pending.is_empty() {
                                if let Some(started) = this.task_started_at {
                                    let secs = started.elapsed().as_secs();
                                    if secs != last_elapsed_sec {
                                        last_elapsed_sec = secs;
                                        cx.notify();
                                    }
                                }
                                return;
                            }
                            for ev in pending {
                                match ev {
                                    WorkerEvent::Log(line) => this.append_log(line),
                                    WorkerEvent::EnvRefreshed(env) => {
                                        this.env_status = env;
                                        this.env_checked = true;
                                        if this.env_status.template_ready {
                                            this.show_env_settings = false;
                                        }
                                    }
                                    WorkerEvent::KeystoreGenerated {
                                        path,
                                        alias,
                                        password,
                                    } => {
                                        this.keystore_path_input
                                            .update(cx, |s, cx| s.set_value(path, window, cx));
                                        this.key_alias_input
                                            .update(cx, |s, cx| s.set_value(alias, window, cx));
                                        this.store_password_input.update(cx, |s, cx| {
                                            s.set_value(password.clone(), window, cx)
                                        });
                                        this.key_password_input
                                            .update(cx, |s, cx| s.set_value(password, window, cx));
                                        this.cert_mode = CertMode::CustomKeystore;
                                        this.sync_inputs_to_config(cx);
                                        let _ = this.config.save();
                                    }
                                    WorkerEvent::Done {
                                        ok,
                                        summary,
                                        open_apk_path,
                                    } => {
                                        this.is_busy = false;
                                        this.task_started_at = None;
                                        this.status_message = summary.clone();
                                        this.append_log(if ok {
                                            format!("[完成] {summary}")
                                        } else {
                                            format!("[失败] {summary}")
                                        });
                                        if ok {
                                            if let Some(apk_path) = open_apk_path {
                                                this.reveal_file_in_explorer(&apk_path);
                                            }
                                        }
                                        this.worker_rx = None;
                                        finished = true;
                                    }
                                }
                            }
                            cx.notify();
                        });
                    });

                    if updated.is_err() || finished {
                        break;
                    }
                }
            })
            .detach();
    }

    fn trigger_init_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.sync_inputs_to_config(cx);
        let _ = self.config.save();

        let offline_sdk = PathBuf::from(self.config.global.offline_sdk_path.trim());
        let target_tpl = PathBuf::from(self.config.global.template_project_path.trim());
        let global_clone = self.config.global.clone();
        let sdk_path = self.env_status.sdk_path.clone();

        self.status_message = "正在初始化模板工程...".to_string();
        let (tx, rx) = mpsc::channel();
        self.start_worker_poller(rx, window, cx);

        std::thread::spawn(move || {
            let tx_log = tx.clone();
            let res = init_template_from_offline_sdk(
                &offline_sdk,
                &target_tpl,
                sdk_path.as_deref(),
                move |line| {
                    let _ = tx_log.send(WorkerEvent::Log(line));
                },
            );
            let new_env = detect_environment(&global_clone);
            let _ = tx.send(WorkerEvent::EnvRefreshed(new_env));
            match res {
                Ok(_) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: true,
                        summary: "内置模板工程初始化成功".to_string(),
                        open_apk_path: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: false,
                        summary: format!("{e:#}"),
                        open_apk_path: None,
                    });
                }
            }
        });
    }

    fn trigger_generate_keystore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.sync_inputs_to_config(cx);

        let env = self.env_status.clone();
        let alias = {
            let a = self.config.active_profile().signing.key_alias.trim();
            if a.is_empty() {
                "uniapp_key".to_string()
            } else {
                a.to_string()
            }
        };
        let password = {
            let pw = self.config.active_profile().signing.store_password.clone();
            if pw.len() >= 6 {
                pw
            } else {
                "123456".to_string()
            }
        };

        let ts = Local::now().format("%Y%m%d_%H%M%S");
        let output_path = app_base_dir()
            .join("workspace")
            .join("keystores")
            .join(format!("app_{ts}.keystore"));

        self.status_message = "正在生成签名证书...".to_string();
        let (tx, rx) = mpsc::channel();
        self.start_worker_poller(rx, window, cx);

        std::thread::spawn(move || {
            let tx_log = tx.clone();
            let res = generate_keystore(&env, &output_path, &alias, &password, move |line| {
                let _ = tx_log.send(WorkerEvent::Log(line));
            });
            match res {
                Ok(_) => {
                    let _ = tx.send(WorkerEvent::KeystoreGenerated {
                        path: normalize_path(&output_path),
                        alias,
                        password,
                    });
                    let _ = tx.send(WorkerEvent::Done {
                        ok: true,
                        summary: "签名证书已生成并自动填入".to_string(),
                        open_apk_path: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: false,
                        summary: format!("{e:#}"),
                        open_apk_path: None,
                    });
                }
            }
        });
    }

    fn trigger_verify_keystore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.sync_inputs_to_config(cx);
        let _ = self.config.save();

        let global = self.config.global.clone();
        let signing = self.config.active_profile().signing.clone();

        self.status_message = "正在校验证书密码...".to_string();
        let (tx, rx) = mpsc::channel();
        self.start_worker_poller(rx, window, cx);

        std::thread::spawn(move || {
            let env = detect_environment(&global);
            let tx_log = tx.clone();
            let res = verify_keystore_signing(&env, &signing, move |line| {
                let _ = tx_log.send(WorkerEvent::Log(line));
            });
            match res {
                Ok(_) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: true,
                        summary: "证书密码与别名校验通过，可以放心打包".to_string(),
                        open_apk_path: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: false,
                        summary: format!("{e:#}"),
                        open_apk_path: None,
                    });
                }
            }
        });
    }

    fn trigger_pack(&mut self, action: PackAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.sync_inputs_to_config(cx);
        let _ = self.config.save();

        let global = self.config.global.clone();
        let profile = self.config.active_profile().clone();

        self.status_message = match action {
            PackAction::BuildApk => "正在打包 APK...".to_string(),
            PackAction::SyncOnly => "正在同步资源...".to_string(),
        };
        let (tx, rx) = mpsc::channel();
        self.start_worker_poller(rx, window, cx);

        std::thread::spawn(move || {
            let started = Instant::now();
            let env = detect_environment(&global);
            let _ = tx.send(WorkerEvent::EnvRefreshed(env.clone()));
            let tx_log = tx.clone();
            let res = run_pack(&global, &profile, &env, action, move |line| {
                let _ = tx_log.send(WorkerEvent::Log(line));
            });
            let elapsed = format_duration(started.elapsed());
            match res {
                Ok(Some(apk_path)) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: true,
                        summary: format!("打包成功（总耗时 {elapsed}）: {}", apk_path.display()),
                        open_apk_path: Some(apk_path),
                    });
                }
                Ok(None) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: true,
                        summary: format!("资源与配置同步完成（总耗时 {elapsed}）"),
                        open_apk_path: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Done {
                        ok: false,
                        summary: format!("{e:#}（耗时 {elapsed}）"),
                        open_apk_path: None,
                    });
                }
            }
        });
    }

    fn pick_folder_for(
        &mut self,
        target: Entity<InputState>,
        reload_manifest_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_dir = existing_dir_hint(&target.read(cx).value())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let args = vec!["--dialog-pick-folder".to_string(), initial_dir];
        self.spawn_external_dialog(args, window, cx, move |this, picked, window, cx| {
            if let Some(folder) = picked {
                let path_str = normalize_path(&folder);
                target.update(cx, |s, cx| s.set_value(path_str, window, cx));
                if reload_manifest_after {
                    this.reload_manifest(window, cx);
                } else {
                    this.sync_inputs_to_config(cx);
                    let _ = this.config.save();
                    cx.notify();
                }
            }
        });
    }

    fn pick_file_for(
        &mut self,
        target: Entity<InputState>,
        filter_name: &str,
        exts: &[&str],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_dir = existing_dir_hint(&target.read(cx).value())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let args = vec![
            "--dialog-pick-file".to_string(),
            filter_name.to_string(),
            exts.join(","),
            initial_dir,
        ];
        self.spawn_external_dialog(args, window, cx, move |this, picked, window, cx| {
            if let Some(file) = picked {
                let path_str = normalize_path(&file);
                target.update(cx, |s, cx| s.set_value(path_str, window, cx));
                this.sync_inputs_to_config(cx);
                let _ = this.config.save();
                cx.notify();
            }
        });
    }

    fn open_folder_in_explorer(&mut self, dir: &str, cx: &mut Context<Self>) {
        let p = PathBuf::from(dir.trim());
        let _ = std::fs::create_dir_all(&p);
        if let Err(e) = Command::new("explorer.exe").arg(&p).spawn() {
            self.append_log(format!("打开目录失败: {e}"));
            cx.notify();
        }
    }

    fn reveal_file_in_explorer(&mut self, file_path: &Path) {
        let res = if file_path.exists() {
            #[cfg(windows)]
            {
                let norm = normalize_path(file_path);
                Command::new("explorer.exe")
                    .raw_arg(format!("/select,\"{norm}\""))
                    .spawn()
            }
            #[cfg(not(windows))]
            {
                let dir = file_path.parent().unwrap_or(file_path);
                Command::new("explorer.exe").arg(dir).spawn()
            }
        } else if let Some(parent) = file_path.parent() {
            let _ = std::fs::create_dir_all(parent);
            Command::new("explorer.exe").arg(parent).spawn()
        } else {
            return;
        };

        match res {
            Ok(_) => self.append_log("已自动打开 APK 所在文件夹"),
            Err(e) => self.append_log(format!("自动打开文件夹失败: {e}")),
        }
    }

    fn copy_logs(&mut self, cx: &mut Context<Self>) {
        let text = self.logs.join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status_message = "已复制全部日志".to_string();
        cx.notify();
    }

    fn open_changelog_modal(&mut self, cx: &mut Context<Self>) {
        self.show_changelog_modal = true;
        cx.notify();
    }

    fn close_changelog_modal(&mut self, cx: &mut Context<Self>) {
        self.show_changelog_modal = false;
        if self.config.last_seen_changelog_version.trim() != CURRENT_RELEASE.version {
            self.config.last_seen_changelog_version = CURRENT_RELEASE.version.to_string();
            let _ = self.config.save();
        }
        cx.notify();
    }

    fn open_external_url(&mut self, url: &str, cx: &mut Context<Self>) {
        #[cfg(windows)]
        {
            let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
        }
        #[cfg(not(windows))]
        {
            let _ = Command::new("xdg-open").arg(url).spawn();
        }
        self.append_log(format!("已打开链接：{url}"));
        cx.notify();
    }

    fn start_update_check(&mut self, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_checking || self.update_downloading {
            return;
        }
        self.update_checking = true;
        if manual {
            self.update_status_text = Some("正在检查 GitHub 最新版本...".to_string());
        }
        let (tx, rx) = mpsc::channel::<UpdateEvent>();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let res = check_latest_release().map_err(|e| e.to_string());
            let _ = tx.send(UpdateEvent::CheckDone(res));
        });
        self.ensure_update_poller(window, cx);
        cx.notify();
    }

    fn start_update_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_downloading {
            return;
        }
        let Some(release) = self.available_update.clone() else {
            return;
        };
        let Some(asset) = release.exe_asset.clone() else {
            self.open_external_url(&release.html_url, cx);
            return;
        };

        self.update_downloading = true;
        self.update_downloaded = 0;
        self.update_total = asset.size;
        self.update_status_text = Some(format!("正在下载 {} ...", asset.name));
        self.append_log(format!("开始下载更新包：{} ({})", asset.name, format_bytes(asset.size)));

        let (tx, rx) = mpsc::channel::<UpdateEvent>();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let res = download_release_asset(&asset, &tx).map_err(|e| e.to_string());
            let _ = tx.send(UpdateEvent::DownloadFinished(res));
        });
        self.ensure_update_poller(window, cx);
        cx.notify();
    }

    fn ensure_update_poller(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak_self = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;
                    let mut keep_polling = true;
                    let _ = cx.update(|_window, cx| {
                        let Some(entity) = weak_self.upgrade() else {
                            keep_polling = false;
                            return;
                        };
                        entity.update(cx, |this, cx| {
                            let mut finished = false;
                            let events: Vec<UpdateEvent> = if let Some(rx) = this.update_rx.as_ref()
                            {
                                let mut drained = Vec::new();
                                while let Ok(ev) = rx.try_recv() {
                                    drained.push(ev);
                                }
                                drained
                            } else {
                                keep_polling = false;
                                Vec::new()
                            };
                            for ev in events {
                                match ev {
                                    UpdateEvent::CheckDone(res) => {
                                        this.update_checking = false;
                                        finished = true;
                                        match res {
                                            Ok(UpdateCheckResult::UpdateAvailable(remote)) => {
                                                let msg = format!(
                                                    "发现新版本 v{}（当前 v{}）",
                                                    remote.version, APP_VERSION
                                                );
                                                this.append_log(msg.clone());
                                                this.update_status_text = Some(msg);
                                                this.available_update = Some(remote);
                                                this.show_changelog_modal = true;
                                            }
                                            Ok(UpdateCheckResult::UpToDate { note, .. }) => {
                                                this.available_update = None;
                                                if this.show_changelog_modal {
                                                    this.update_status_text = Some(note);
                                                }
                                            }
                                            Err(err) => {
                                                let msg = format!("检查更新失败：{err}");
                                                this.append_log(msg.clone());
                                                if this.show_changelog_modal {
                                                    this.update_status_text = Some(msg);
                                                }
                                            }
                                        }
                                    }
                                    UpdateEvent::DownloadProgress { downloaded, total } => {
                                        this.update_downloaded = downloaded;
                                        if total > 0 {
                                            this.update_total = total;
                                        }
                                    }
                                    UpdateEvent::DownloadFinished(res) => {
                                        this.update_downloading = false;
                                        finished = true;
                                        match res {
                                            Ok(downloaded_path) => {
                                                this.append_log(format!(
                                                    "更新包下载完成：{}，准备替换并重启...",
                                                    downloaded_path.display()
                                                ));
                                                match apply_update_and_restart(&downloaded_path) {
                                                    Ok(()) => {
                                                        std::process::exit(0);
                                                    }
                                                    Err(err) => {
                                                        let msg = format!(
                                                            "自动替换失败：{err}（可手动下载替换）"
                                                        );
                                                        this.append_log(msg.clone());
                                                        this.update_status_text = Some(msg);
                                                    }
                                                }
                                            }
                                            Err(err) => {
                                                let msg = format!("下载更新失败：{err}");
                                                this.append_log(msg.clone());
                                                this.update_status_text = Some(msg);
                                            }
                                        }
                                    }
                                }
                                cx.notify();
                            }
                            if finished {
                                this.update_rx = None;
                                keep_polling = false;
                            }
                        });
                    });
                    if !keep_polling {
                        break;
                    }
                }
            })
            .detach();
    }

    fn render_changelog_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let release = &CURRENT_RELEASE;
        let remote = self.available_update.as_ref();
        let icon_path = app_base_dir().join("assets").join("app-icon.png");
        let has_icon_file = icon_path.exists();

        let header_icon = if has_icon_file {
            div()
                .size(px(40.0))
                .rounded(px(10.0))
                .overflow_hidden()
                .flex_shrink_0()
                .border_1()
                .border_color(rgb(0xe5e7eb))
                .child(img(icon_path).size_full())
        } else {
            div()
                .size(px(40.0))
                .rounded(px(10.0))
                .flex_shrink_0()
                .bg(rgb(0x0f172a))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(15.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xffffff))
                .child("HB")
        };

        let (header_title, header_sub) = if let Some(r) = remote {
            (
                format!("{APP_NAME} 发现新版本 {}", r.version),
                format!(
                    "当前版本 v{APP_VERSION}{}",
                    if r.published_at.is_empty() {
                        String::new()
                    } else {
                        format!(" · {} 发布", r.published_at)
                    }
                ),
            )
        } else {
            (
                format!("{APP_NAME} {} 的更新内容", release.version),
                format!("{} 发布", release.released_at),
            )
        };

        let mut body = v_flex().w_full().gap(px(14.0));

        if let Some(r) = remote {
            // 新版本提示横幅
            let asset_hint = if let Some(asset) = &r.exe_asset {
                format!(
                    "已找到更新包 {}（{}），点击右下角按钮将自动下载、替换并重启应用。",
                    asset.name,
                    format_bytes(asset.size)
                )
            } else {
                "当前 Release 未包含 .exe 资产，请点击右下角前往 GitHub 下载页面手动更新。"
                    .to_string()
            };
            body = body.child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .bg(rgb(0xecfdf3))
                    .border_1()
                    .border_color(rgb(0xbbf7d0))
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(rgb(0x166534))
                    .child(asset_hint),
            );

            // 下载进度条
            if self.update_downloading {
                let pct = if self.update_total > 0 {
                    ((self.update_downloaded as f64 / self.update_total as f64) * 100.0)
                        .clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let bar_text = if self.update_total > 0 {
                    format!(
                        "正在下载：{:.0}%  ({} / {})",
                        pct,
                        format_bytes(self.update_downloaded),
                        format_bytes(self.update_total)
                    )
                } else {
                    format!("正在下载：{}", format_bytes(self.update_downloaded))
                };
                body = body.child(
                    v_flex()
                        .w_full()
                        .gap(px(6.0))
                        .p(px(12.0))
                        .rounded(px(8.0))
                        .bg(rgb(0xffffff))
                        .border_1()
                        .border_color(rgb(0xe5e7eb))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0x111827))
                                .child(bar_text),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(8.0))
                                .rounded(px(999.0))
                                .bg(rgb(0xe5e7eb))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative((pct as f32 / 100.0).max(0.02)))
                                        .bg(rgb(0x0f766e)),
                                ),
                        ),
                );
            }

            // 远端 Release 说明卡片
            let lines = parse_release_body_lines(&r.body);
            if !lines.is_empty() {
                body = body.child(
                    v_flex()
                        .w_full()
                        .gap(px(8.0))
                        .p(px(12.0))
                        .rounded(px(8.0))
                        .bg(rgb(0xffffff))
                        .border_1()
                        .border_color(rgb(0xe5e7eb))
                        .when(!r.title.trim().is_empty(), |col| {
                            col.child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x111827))
                                    .child(r.title.clone()),
                            )
                        })
                        .children(lines.into_iter().map(|line| {
                            div()
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(rgb(0x374151))
                                .child(format!("• {line}"))
                        })),
                );
            }
        } else {
            // 顶部摘要段落
            let mut summary_col = v_flex().w_full().gap(px(8.0));
            for paragraph in release.summaries {
                summary_col = summary_col.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(20.0))
                        .text_color(rgb(0x374151))
                        .child(*paragraph),
                );
            }
            body = body.child(summary_col);

            // 分类区块（徽章 + 2列卡片网格）
            for section in release.sections {
                let kind = section.kind;
                let badge = h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .bg(rgb(kind.badge_bg()))
                    .border_1()
                    .border_color(rgb(kind.badge_border()))
                    .child(
                        div()
                            .size(px(6.0))
                            .rounded(px(999.0))
                            .bg(rgb(kind.dot_color())),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(kind.badge_text()))
                            .child(kind.label()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(kind.badge_text()))
                            .child(section.items.len().to_string()),
                    );

                let mut grid = v_flex().w_full().gap(px(10.0));
                for pair in section.items.chunks(2) {
                    let mut row = h_flex().w_full().gap(px(10.0)).items_stretch();
                    for item in pair {
                        let mut desc = item.description.to_string();
                        if let Some(tag) = item.ref_tag {
                            desc.push_str(&format!(" ({tag})"));
                        }
                        row = row.child(
                            v_flex()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(5.0))
                                .p(px(12.0))
                                .rounded(px(8.0))
                                .bg(rgb(0xffffff))
                                .border_1()
                                .border_color(rgb(0xe5e7eb))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0x111827))
                                        .child(item.title),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .line_height(px(18.0))
                                        .text_color(rgb(0x4b5563))
                                        .child(desc),
                                ),
                        );
                    }
                    if pair.len() == 1 {
                        row = row.child(div().flex_1().min_w(px(0.0)));
                    }
                    grid = grid.child(row);
                }

                body = body.child(
                    v_flex()
                        .w_full()
                        .gap(px(10.0))
                        .child(h_flex().child(badge))
                        .child(grid),
                );
            }
        }

        if let Some(status) = self.update_status_text.as_deref()
            && !self.update_downloading
        {
            body = body.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(0xf3f4f6))
                    .text_size(px(12.0))
                    .text_color(rgb(0x4b5563))
                    .child(status.to_string()),
            );
        }

        let github_target = remote
            .map(|r| r.html_url.clone())
            .unwrap_or_else(|| GITHUB_REPO_URL.to_string());
        let has_exe_asset = remote.and_then(|r| r.exe_asset.as_ref()).is_some();

        // 全屏半透明遮罩 + 居中弹窗
        div()
            .id("changelog-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000059))
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if !this.update_downloading {
                        this.close_changelog_modal(cx);
                    }
                }),
            )
            .child(
                v_flex()
                    .id("changelog-dialog")
                    .w_full()
                    .max_w(px(640.0))
                    .max_h(px(640.0))
                    .bg(rgb(0xffffff))
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(rgb(0xe5e7eb))
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    // 弹窗头部
                    .child(
                        h_flex()
                            .w_full()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(12.0))
                            .px(px(20.0))
                            .py(px(16.0))
                            .bg(rgb(0xffffff))
                            .border_b_1()
                            .border_color(rgb(0xf3f4f6))
                            .child(header_icon)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(0x111827))
                                            .child(header_title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(rgb(0x6b7280))
                                            .child(header_sub),
                                    ),
                            ),
                    )
                    // 可滚动正文
                    .child(
                        div()
                            .id("changelog-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .bg(rgb(0xf9fafb))
                            .px(px(20.0))
                            .py(px(16.0))
                            .child(body),
                    )
                    // 弹窗底部操作栏
                    .child(
                        h_flex()
                            .w_full()
                            .flex_shrink_0()
                            .justify_between()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(20.0))
                            .py(px(12.0))
                            .bg(rgb(0xffffff))
                            .border_t_1()
                            .border_color(rgb(0xe5e7eb))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("changelog-github-link")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(6.0))
                                            .rounded(px(6.0))
                                            .hover(|s| s.bg(rgb(0xf3f4f6)))
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0x374151))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_external_url(&github_target, cx);
                                            }))
                                            .child("在 GitHub 上查看 ↗"),
                                    )
                                    .child(
                                        Button::new("changelog-check-update-btn")
                                            .small()
                                            .label(if self.update_checking {
                                                "检查中..."
                                            } else {
                                                "检查更新"
                                            })
                                            .disabled(
                                                self.update_checking || self.update_downloading,
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.start_update_check(true, window, cx);
                                            })),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .when(remote.is_some(), |row| {
                                        row.child(
                                            Button::new("changelog-later-btn")
                                                .label("稍后")
                                                .disabled(self.update_downloading)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.close_changelog_modal(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("changelog-update-now-btn")
                                                .primary()
                                                .label(if self.update_downloading {
                                                    "下载中..."
                                                } else if has_exe_asset {
                                                    "立即下载并更新"
                                                } else {
                                                    "前往下载页"
                                                })
                                                .disabled(self.update_downloading)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.start_update_download(window, cx);
                                                })),
                                        )
                                    })
                                    .when(remote.is_none(), |row| {
                                        row.child(
                                            Button::new("changelog-close-btn")
                                                .primary()
                                                .label("关闭")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.close_changelog_modal(cx);
                                                })),
                                        )
                                    }),
                            ),
                    ),
            )
    }

    fn render_env_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let arrow = if self.show_env_settings { "▼" } else { "▶" };
        let all_ready =
            self.env_status.jdk_ready && self.env_status.sdk_ready && self.env_status.template_ready;
        let summary_text = if self.env_checked {
            format!("[{}]", self.env_status.summary_text())
        } else {
            "[正在后台检测 JDK / Android SDK...]".to_string()
        };
        let badge_color = if !self.env_checked {
            rgb(0x6b7280)
        } else if all_ready {
            rgb(0x16a34a)
        } else {
            rgb(0xd97706)
        };

        v_flex()
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(0xe5e7eb))
            .rounded(px(8.0))
            .px(px(14.0))
            .py(px(10.0))
            .gap(px(10.0))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .id("toggle-env-btn")
                            .cursor_pointer()
                            .items_center()
                            .gap(px(8.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_env_settings = !this.show_env_settings;
                                cx.notify();
                            }))
                            .child(div().text_size(px(12.0)).text_color(rgb(0x6b7280)).child(arrow))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x111827))
                                    .child("离线打包环境设置"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(badge_color)
                                    .child(summary_text),
                            ),
                    )
                    .child(
                        Button::new("refresh-env")
                            .small()
                            .ghost()
                            .label("重新检测")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh_env(window, cx);
                            })),
                    ),
            )
            .when(self.show_env_settings, |card| {
                let offline_sdk_input = self.offline_sdk_input.clone();
                let template_dir_input = self.template_dir_input.clone();
                let output_dir_input = self.output_dir_input.clone();
                let jdk_path_input = self.jdk_path_input.clone();
                let android_sdk_input = self.android_sdk_input.clone();

                card.child(
                    v_flex()
                        .pt(px(8.0))
                        .border_t_1()
                        .border_color(rgb(0xf3f4f6))
                        .gap(px(8.0))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("离线 SDK 目录"))
                                .child(div().flex_1().child(Input::new(&self.offline_sdk_input).small()))
                                .child(
                                    Button::new("pick-offline-sdk")
                                        .small()
                                        .label("浏览...")
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_folder_for(
                                                offline_sdk_input.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("download-offline-sdk")
                                        .small()
                                        .ghost()
                                        .label("下载离线 SDK")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let _ = Command::new("cmd")
                                                .args([
                                                    "/C",
                                                    "start",
                                                    "",
                                                    "https://nativesupport.dcloud.net.cn/AppDocs/download/android.html",
                                                ])
                                                .spawn();
                                            this.append_log("已打开 DCloud 官方 Android 离线 SDK 下载页，下载解压后在此选择目录并点击「初始化模板工程」。");
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("init-template")
                                        .small()
                                        .primary()
                                        .label("初始化模板工程")
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.trigger_init_template(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("内置模板目录"))
                                .child(div().flex_1().child(Input::new(&self.template_dir_input).small()))
                                .child(
                                    Button::new("pick-template-dir")
                                        .small()
                                        .label("浏览...")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_folder_for(
                                                template_dir_input.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("APK 输出目录"))
                                .child(div().flex_1().child(Input::new(&self.output_dir_input).small()))
                                .child(
                                    Button::new("pick-output-dir")
                                        .small()
                                        .label("浏览...")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_folder_for(
                                                output_dir_input.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("JDK (可选)"))
                                .child(div().flex_1().child(Input::new(&self.jdk_path_input).small()))
                                .child(
                                    Button::new("pick-jdk")
                                        .small()
                                        .label("浏览")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_folder_for(
                                                jdk_path_input.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(label_box("SDK (可选)"))
                                .child(div().flex_1().child(Input::new(&self.android_sdk_input).small()))
                                .child(
                                    Button::new("pick-sdk")
                                        .small()
                                        .label("浏览")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_folder_for(
                                                android_sdk_input.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                )
            })
    }

    fn render_hbx_style_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let project_dir_input = self.project_dir_input.clone();
        let keystore_path_input = self.keystore_path_input.clone();
        let custom_resource_dir_input = self.custom_resource_dir_input.clone();
        let override_icon_input = self.override_icon_input.clone();
        let override_splash_input = self.override_splash_input.clone();

        let store_pw_empty = self.cert_mode == CertMode::CustomKeystore
            && self.package_type == PackageType::Release
            && self.store_password_input.read(cx).value().is_empty();
        let appkey_empty = self.dcloud_appkey_input.read(cx).value().trim().is_empty();

        v_flex()
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(0xe5e7eb))
            .rounded(px(8.0))
            .p(px(16.0))
            .gap(px(12.0))
            // 顶部：项目目录 + manifest 自动识别信息
            .child(
                v_flex()
                    .gap(px(6.0))
                    .pb(px(10.0))
                    .border_b_1()
                    .border_color(rgb(0xf3f4f6))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(label_box("项目目录"))
                            .child(div().flex_1().child(Input::new(&self.project_dir_input).small()))
                            .child(
                                Button::new("pick-project-dir")
                                    .small()
                                    .label("浏览...")
                                    .disabled(self.is_busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.pick_folder_for(
                                            project_dir_input.clone(),
                                            true,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("reload-manifest")
                                    .small()
                                    .ghost()
                                    .label("刷新配置")
                                    .disabled(self.is_busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reload_manifest(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .pl(px(114.0))
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(if self.manifest_info.found {
                                        rgb(0x2563eb)
                                    } else {
                                        rgb(0xd97706)
                                    })
                                    .child(self.manifest_info.summary_badge()),
                            ),
                    ),
            )
            // 1. Android 包名 + 版本号（支持直接读写 manifest.config.ts）+ DCloud AppKey
            .child(
                h_flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .items_center()
                            .gap(px(8.0))
                            .child(label_box("Android包名"))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.package_name_input).small()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w(px(145.0))
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(13.0))
                                    .text_color(rgb(0x374151))
                                    .child("版本名"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.override_version_name_input).small()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w(px(125.0))
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(13.0))
                                    .text_color(rgb(0x374151))
                                    .child("版本号"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.override_version_code_input).small()),
                            ),
                    )
                    .child(
                        Button::new("save-version-ts")
                            .small()
                            .ghost()
                            .label("写回版本")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_version_to_project(cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(4.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(label_box("DCloud AppKey"))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.dcloud_appkey_input).small()),
                            )
                            .child(
                                Button::new("open-dcloud-dev")
                                    .small()
                                    .ghost()
                                    .label("申请 AppKey")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let _ = Command::new("cmd")
                                            .args(["/C", "start", "", "https://dev.dcloud.net.cn/"])
                                            .spawn();
                                        this.append_log("已打开 DCloud 开发者中心 (https://dev.dcloud.net.cn/)，进入对应应用 -> 离线打包 Key 管理即可生成 AppKey。");
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(appkey_empty, |s| {
                        s.child(
                            div()
                                .pl(px(114.0))
                                .text_size(px(11.0))
                                .text_color(rgb(0xdc2626))
                                .child("提示：离线打包必填 DCloud AppKey，未填写将无法启动（可先点下方「校验密码」获取证书 MD5/SHA1/SHA256）"),
                        )
                    }),
            )
            // 2. Android 证书选择（完全对标 HBuilderX）
            .child(
                v_flex()
                    .gap(px(10.0))
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(rgb(0xf3f4f6))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(24.0))
                            .child(radio_item(
                                "cert-custom",
                                "使用自有证书",
                                self.cert_mode == CertMode::CustomKeystore,
                                cx.listener(|this, _, _, cx| {
                                    this.cert_mode = CertMode::CustomKeystore;
                                    this.sync_inputs_to_config(cx);
                                    let _ = this.config.save();
                                    cx.notify();
                                }),
                            ))
                            .child(radio_item(
                                "cert-public",
                                "使用公共测试证书（免证书密码，适合快速测试）",
                                self.cert_mode == CertMode::PublicTest,
                                cx.listener(|this, _, _, cx| {
                                    this.cert_mode = CertMode::PublicTest;
                                    this.sync_inputs_to_config(cx);
                                    let _ = this.config.save();
                                    cx.notify();
                                }),
                            )),
                    )
                    .when(self.cert_mode == CertMode::CustomKeystore, |sec| {
                        sec.child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("证书文件"))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.keystore_path_input).small()),
                                )
                                .child(
                                    Button::new("pick-keystore")
                                        .small()
                                        .label("浏览...")
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_file_for(
                                                keystore_path_input.clone(),
                                                "Android 签名证书",
                                                &["keystore", "jks"],
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("verify-keystore")
                                        .small()
                                        .label("校验密码")
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.trigger_verify_keystore(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("gen-keystore")
                                        .small()
                                        .ghost()
                                        .label("一键生成证书")
                                        .disabled(self.is_busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.trigger_generate_keystore(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(14.0))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(label_box("证书库密码"))
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&self.store_password_input).small()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(label_box("证书别名"))
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&self.key_alias_input).small()),
                                        ),
                                ),
                        )
                        .when(store_pw_empty, |s| {
                            s.child(
                                div()
                                    .pl(px(114.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xdc2626))
                                    .child("提示：打正式包前请填写证书库密码"),
                            )
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("证书私钥密码"))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.key_password_input).small()),
                                ),
                        )
                    }),
            )
            // 3. 打包类型 & 前端资源方式（对标 HBuilderX 底部单选区）
            .child(
                v_flex()
                    .gap(px(8.0))
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(rgb(0xf3f4f6))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(24.0))
                            .child(label_box("打包类型"))
                            .child(radio_item(
                                "pkg-release",
                                "打正式包 (Release)",
                                self.package_type == PackageType::Release,
                                cx.listener(|this, _, _, cx| {
                                    this.package_type = PackageType::Release;
                                    this.sync_inputs_to_config(cx);
                                    let _ = this.config.save();
                                    cx.notify();
                                }),
                            ))
                            .child(radio_item(
                                "pkg-debug",
                                "打调试测试包 (Debug)",
                                self.package_type == PackageType::Debug,
                                cx.listener(|this, _, _, cx| {
                                    this.package_type = PackageType::Debug;
                                    this.sync_inputs_to_config(cx);
                                    let _ = this.config.save();
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(24.0))
                            .child(label_box("前端资源"))
                            .child(radio_item(
                                "src-build",
                                "自动编译源码 (pnpm build:app)",
                                self.resource_source_mode == ResourceSourceMode::BuildFromSource,
                                cx.listener(|this, _, _, cx| {
                                    this.resource_source_mode = ResourceSourceMode::BuildFromSource;
                                    this.sync_inputs_to_config(cx);
                                    let _ = this.config.save();
                                    cx.notify();
                                }),
                            ))
                            .child(radio_item(
                                "src-reuse",
                                "直接复用已有 dist/build/app（更快）",
                                self.resource_source_mode == ResourceSourceMode::ReuseExisting,
                                cx.listener(|this, _, _, cx| {
                                    this.resource_source_mode = ResourceSourceMode::ReuseExisting;
                                    this.sync_inputs_to_config(cx);
                                    let _ = this.config.save();
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(label_box("CPU 架构(ABI)"))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Select::new(&self.abi_select).small().disabled(self.is_busy)),
                            ),
                    ),
            )
            // 4. 高级覆盖（默认折叠：平时全部走 manifest.json，不需要碰这里）
            .child(
                v_flex()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(rgb(0xf3f4f6))
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .id("toggle-advanced")
                            .cursor_pointer()
                            .items_center()
                            .gap(px(6.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_advanced_override = !this.show_advanced_override;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(0x6b7280))
                                    .child(if self.show_advanced_override { "▼" } else { "▶" }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(0x4b5563))
                                    .child("高级覆盖项（可选：留空则全部自动使用项目 manifest.json 配置）"),
                            ),
                    )
                    .when(self.show_advanced_override, |sec| {
                        sec.child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("自定义资源目录"))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.custom_resource_dir_input).small()),
                                )
                                .child(
                                    Button::new("pick-custom-res")
                                        .small()
                                        .label("浏览")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_folder_for(
                                                custom_resource_dir_input.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("前端构建命令"))
                                .child(div().flex_1().child(Input::new(&self.frontend_cmd_input).small())),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("覆盖应用名"))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.override_app_name_input).small()),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(label_box("覆盖图标"))
                                .child(div().flex_1().child(Input::new(&self.override_icon_input).small()))
                                .child(
                                    Button::new("pick-icon")
                                        .small()
                                        .label("选择")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_file_for(
                                                override_icon_input.clone(),
                                                "图片",
                                                &["png", "jpg", "jpeg", "webp"],
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(label_box("开屏启动图"))
                                .child(div().flex_1().child(Input::new(&self.override_splash_input).small()))
                                .child(
                                    Button::new("pick-splash")
                                        .small()
                                        .label("选择")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_file_for(
                                                override_splash_input.clone(),
                                                "图片",
                                                &["png", "jpg", "jpeg", "webp"],
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                    }),
            )
    }

    fn render_footer_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let profiles = self.config.profiles.clone();
        let active_idx = self.config.active_profile_index;

        h_flex()
            .justify_between()
            .items_center()
            .gap(px(10.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_wrap()
                    .children(profiles.into_iter().enumerate().map(|(i, p)| {
                        let is_active = i == active_idx;
                        let btn = Button::new(("profile-chip", i))
                            .small()
                            .label(p.name)
                            .disabled(self.is_busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.switch_profile(i, window, cx);
                            }));
                        if is_active { btn.primary() } else { btn.ghost() }
                    }))
                    .child(
                        Button::new("add-profile")
                            .small()
                            .ghost()
                            .label("+ 新增项目")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_profile(window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("sync-only")
                            .small()
                            .label("仅同步资源")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger_pack(PackAction::SyncOnly, window, cx);
                            })),
                    )
                    .child(
                        Button::new("open-output")
                            .small()
                            .label("打开 APK 目录")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let dir = this.output_dir_input.read(cx).value().to_string();
                                this.open_folder_in_explorer(&dir, cx);
                            })),
                    )
                    .child(
                        Button::new("pack-now")
                            .primary()
                            .label("打包 (P)")
                            .disabled(self.is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger_pack(PackAction::BuildApk, window, cx);
                            })),
                    ),
            )
    }

    fn render_log_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let start = self.logs.len().saturating_sub(300);
        let visible_logs: Vec<SharedString> = self.logs[start..]
            .iter()
            .cloned()
            .map(SharedString::from)
            .collect();

        v_flex()
            .flex_1()
            .min_h(px(180.0))
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(0xe5e7eb))
            .rounded(px(8.0))
            .p(px(12.0))
            .gap(px(8.0))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(10.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x111827))
                                    .child(format!("执行日志 ({} 条)", self.logs.len())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(if self.is_busy {
                                        rgb(0x2563eb)
                                    } else {
                                        rgb(0x6b7280)
                                    })
                                    .child(if self.is_busy {
                                        if let Some(started) = self.task_started_at {
                                            format!(
                                                "{} (已耗时 {})",
                                                self.status_message,
                                                format_elapsed_whole(started.elapsed())
                                            )
                                        } else {
                                            self.status_message.clone()
                                        }
                                    } else {
                                        self.status_message.clone()
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.0))
                            .child(
                                Button::new("copy-logs")
                                    .small()
                                    .ghost()
                                    .label("复制日志")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_logs(cx);
                                    })),
                            )
                            .child(
                                Button::new("clear-logs")
                                    .small()
                                    .ghost()
                                    .label("清空")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logs.clear();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("log-scroll")
                    .flex_1()
                    .min_h(px(140.0))
                    .max_h(px(280.0))
                    .overflow_y_scroll()
                    .bg(rgb(0xf9fafb))
                    .border_1()
                    .border_color(rgb(0xf3f4f6))
                    .rounded(px(6.0))
                    .p(px(10.0))
                    .child(
                        v_flex().gap(px(3.0)).children(if visible_logs.is_empty() {
                            vec![
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(0x9ca3af))
                                    .child("暂无日志")
                                    .into_any_element(),
                            ]
                        } else {
                            visible_logs
                                .into_iter()
                                .map(|line| {
                                    let color = if line.contains("[失败]")
                                        || line.contains("ERROR")
                                        || line.contains("FAILURE")
                                    {
                                        rgb(0xdc2626)
                                    } else if line.contains("[完成]") || line.contains("成功") {
                                        rgb(0x16a34a)
                                    } else {
                                        rgb(0x374151)
                                    };
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(color)
                                        .child(line)
                                        .into_any_element()
                                })
                                .collect()
                        }),
                    ),
            )
    }
}

fn format_elapsed_whole(duration: Duration) -> String {
    let total = duration.as_secs();
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours} 小时 {mins} 分 {secs} 秒")
    } else if mins > 0 {
        format!("{mins} 分 {secs} 秒")
    } else {
        format!("{secs} 秒")
    }
}

fn existing_dir_hint(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    if p.is_dir() {
        Some(p)
    } else {
        p.parent().filter(|parent| parent.is_dir()).map(Path::to_path_buf)
    }
}

fn label_box(text: &'static str) -> impl IntoElement {
    div()
        .w(px(106.0))
        .flex_shrink_0()
        .text_size(px(13.0))
        .text_color(rgb(0x374151))
        .child(text)
}

fn radio_item(
    id: &'static str,
    label: &'static str,
    selected: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .cursor_pointer()
        .items_center()
        .gap(px(6.0))
        .on_click(on_click)
        .child(
            div()
                .w(px(15.0))
                .h(px(15.0))
                .rounded(px(99.0))
                .border_1()
                .border_color(if selected {
                    rgb(0x2563eb)
                } else {
                    rgb(0x9ca3af)
                })
                .bg(rgb(0xffffff))
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |d| {
                    d.child(
                        div()
                            .w(px(8.0))
                            .h(px(8.0))
                            .rounded(px(99.0))
                            .bg(rgb(0x2563eb)),
                    )
                }),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(if selected {
                    rgb(0x111827)
                } else {
                    rgb(0x4b5563)
                })
                .child(label),
        )
}

impl Render for PackerApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let project_title = if self.manifest_info.found && !self.manifest_info.app_name.is_empty() {
            format!("{} - App 本地打包", self.manifest_info.app_name)
        } else {
            "HBuilderX 极简本地打包工具".to_string()
        };

        let has_unread_changelog =
            self.config.last_seen_changelog_version.trim() != CURRENT_RELEASE.version
                || self.available_update.is_some();
        let version_badge_label = if let Some(remote) = &self.available_update {
            format!("发现新版本 v{}", remote.version)
        } else {
            format!("v{APP_VERSION} 更新内容")
        };

        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("main-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .bg(rgb(0xf5f6f8))
                    .p(px(16.0))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(12.0))
                            // 标题栏
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(18.0))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgb(0x111827))
                                            .child(project_title),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(0x6b7280))
                                                    .child("Android (apk包) · 本地离线打包"),
                                            )
                                            .child(
                                                h_flex()
                                                    .id("open-changelog-btn")
                                                    .cursor_pointer()
                                                    .items_center()
                                                    .gap(px(5.0))
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(0xffffff))
                                                    .border_1()
                                                    .border_color(rgb(0xe5e7eb))
                                                    .hover(|s| s.bg(rgb(0xf3f4f6)))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.open_changelog_modal(cx);
                                                    }))
                                                    .when(has_unread_changelog, |b| {
                                                        b.child(
                                                            div()
                                                                .size(px(6.0))
                                                                .rounded(px(999.0))
                                                                .bg(rgb(0x16a34a)),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(0x374151))
                                                            .child(version_badge_label),
                                                    ),
                                            ),
                                    ),
                            )
                    // 顶部：离线打包环境设置（折叠）
                    .child(self.render_env_card(cx))
                    // 首次未初始化模板时的醒目一键引导条
                    .when(self.env_checked && !self.env_status.template_ready, |col| {
                        col.child(
                            h_flex()
                                .bg(rgb(0xfffbeb))
                                .border_1()
                                .border_color(rgb(0xfcd34d))
                                .rounded(px(8.0))
                                .px(px(14.0))
                                .py(px(10.0))
                                .justify_between()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(12.0))
                                        .text_color(rgb(0x92400e))
                                        .child("首次打包需初始化 DCloud Android 离线 SDK 模板（仅需一次）：下载官方离线 SDK 后，直接选 .zip 压缩包即可自动解压并初始化。"),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap(px(6.0))
                                        .child(
                                            Button::new("guide-download-sdk")
                                                .small()
                                                .label("1. 下载离线 SDK")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let _ = Command::new("cmd")
                                                        .args([
                                                            "/C",
                                                            "start",
                                                            "",
                                                            "https://nativesupport.dcloud.net.cn/AppDocs/download/android.html",
                                                        ])
                                                        .spawn();
                                                    this.append_log("已打开 DCloud 官方 Android 离线 SDK 下载页。");
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("guide-pick-zip")
                                                .small()
                                                .primary()
                                                .label("2. 选 .zip 一键初始化")
                                                .disabled(self.is_busy)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.pick_sdk_zip_and_init(window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("guide-pick-dir")
                                                .small()
                                                .label("选解压目录")
                                                .disabled(self.is_busy)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.pick_sdk_folder_and_init(window, cx);
                                                })),
                                        ),
                                ),
                        )
                    })
                    // 主体：HBuilderX 风格打包配置卡片
                    .child(self.render_hbx_style_card(cx))
                    // 底部操作栏（预设切换 + 打包(P)）
                    .child(self.render_footer_bar(cx))
                    // 实时执行日志
                    .child(self.render_log_card(cx)),
            ),
            )
            .when(self.show_changelog_modal, |root| {
                root.child(self.render_changelog_modal(cx))
            })
    }
}
