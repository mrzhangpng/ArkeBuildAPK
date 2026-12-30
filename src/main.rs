#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod env_check;
mod packer;
mod shortcut;
mod splash;
mod ui;

use gpui::{App, AppContext, Bounds, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_component::Root;
use gpui_platform::application;
use ui::PackerApp;

fn main() {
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
