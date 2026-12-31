#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod changelog;
mod config;
mod env_check;
mod packer;
mod shortcut;
mod splash;
mod ui;
mod updater;

use chrono::Local;
use gpui::{App, AppContext, Bounds, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_component::Root;
use gpui_platform::application;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use ui::PackerApp;

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let log_path = config::app_base_dir().join("hbx-packer-crash.log");
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let bt = std::backtrace::Backtrace::force_capture();
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
            let _ = writeln!(
                f,
                "========== [{ts}] PANIC at {loc} ==========\n{payload}\n{bt}\n"
            );
        }
    }));
}

/// 独立子进程模式：在完全不初始化 GPUI / D3D11 / OLE 的干净进程中运行系统原生文件/目录选择框，
/// 彻底规避 Windows Shell 扩展、COM 冲突或嵌套消息循环导致主界面闪退的问题。
fn maybe_run_dialog_helper() -> bool {
    let args: Vec<String> = std::env::args().collect();
    let Some(mode) = args.get(1).map(|s| s.as_str()) else {
        return false;
    };

    match mode {
        "--dialog-pick-folder" => {
            let mut dialog = rfd::FileDialog::new();
            if let Some(dir) = args.get(2).filter(|s| !s.trim().is_empty()) {
                let p = PathBuf::from(dir);
                if p.is_dir() {
                    dialog = dialog.set_directory(p);
                }
            }
            if let Some(picked) = dialog.pick_folder() {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(picked.to_string_lossy().as_bytes());
                let _ = out.flush();
            }
            true
        }
        "--dialog-pick-file" => {
            let filter_name = args.get(2).map(|s| s.as_str()).unwrap_or("文件");
            let exts_raw = args.get(3).map(|s| s.as_str()).unwrap_or("");
            let exts: Vec<&str> = exts_raw
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            let mut dialog = rfd::FileDialog::new();
            if !exts.is_empty() {
                dialog = dialog.add_filter(filter_name, &exts);
            }
            if let Some(dir) = args.get(4).filter(|s| !s.trim().is_empty()) {
                let p = PathBuf::from(dir);
                if p.is_dir() {
                    dialog = dialog.set_directory(p);
                }
            }
            if let Some(picked) = dialog.pick_file() {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(picked.to_string_lossy().as_bytes());
                let _ = out.flush();
            }
            true
        }
        _ => false,
    }
}

fn main() {
    install_panic_hook();

    if maybe_run_dialog_helper() {
        return;
    }

    application().run(|cx: &mut App| {
        gpui_component::init(cx);

        let bounds = Bounds::centered(None, size(px(960.0), px(780.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("HBuilderX 极简本地打包工具".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| PackerApp::new(window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
