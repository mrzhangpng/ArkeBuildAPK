//! 版本更新内容定义（用于启动时与手动点击时展示“更新内容”弹窗）

pub const APP_NAME: &str = "HBuilderX 极简本地打包工具";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO_URL: &str = "https://github.com/mrzhangpng/ArkeBuildAPK";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ChangeKind {
    Feature,
    Improvement,
    Fix,
}

impl ChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            ChangeKind::Feature => "新功能",
            ChangeKind::Improvement => "体验改进",
            ChangeKind::Fix => "问题修复",
        }
    }

    pub fn dot_color(self) -> u32 {
        match self {
            ChangeKind::Feature => 0x16a34a,
            ChangeKind::Improvement => 0x2563eb,
            ChangeKind::Fix => 0xd97706,
        }
    }

    pub fn badge_bg(self) -> u32 {
        match self {
            ChangeKind::Feature => 0xecfdf3,
            ChangeKind::Improvement => 0xeff6ff,
            ChangeKind::Fix => 0xfffbeb,
        }
    }

    pub fn badge_border(self) -> u32 {
        match self {
            ChangeKind::Feature => 0xbbf7d0,
            ChangeKind::Improvement => 0xbfdbfe,
            ChangeKind::Fix => 0xfde68a,
        }
    }

    pub fn badge_text(self) -> u32 {
        match self {
            ChangeKind::Feature => 0x166534,
            ChangeKind::Improvement => 0x1e40af,
            ChangeKind::Fix => 0x92400e,
        }
    }
}

pub struct ChangeItem {
    pub title: &'static str,
    pub description: &'static str,
    pub ref_tag: Option<&'static str>,
}

pub struct ChangeSection {
    pub kind: ChangeKind,
    pub items: &'static [ChangeItem],
}

pub struct ReleaseNotes {
    pub version: &'static str,
    pub released_at: &'static str,
    pub summaries: &'static [&'static str],
    pub sections: &'static [ChangeSection],
}

const V0_1_4_FEATURES: &[ChangeItem] = &[
    ChangeItem {
        title: "自动同步 Android 权限与特性",
        description: "打包前自动从前端 manifest.json 与原生插件声明中收集权限，并按模块（扫码/相机、蓝牙、指纹）补齐基础权限，幂等写入 AndroidManifest.xml。",
        ref_tag: None,
    },
    ChangeItem {
        title: "应用内更新内容弹窗",
        description: "版本升级或首次启动时自动展示本次更新摘要与分类卡片，也可随时点击右上角版本号按钮查看。",
        ref_tag: None,
    },
    ChangeItem {
        title: "GitHub Releases 在线检查与自更新",
        description: "支持自动/手动检查 GitHub 最新 Release、展示下载进度，并在下载完成后自动覆盖主程序并重启。",
        ref_tag: None,
    },
    ChangeItem {
        title: "通用开屏页、CPU 架构与本地资源全量替换",
        description: "支持自动生成通用开屏页启动图、选择目标 CPU 架构预设，并在打包时全量替换本地静态资源。",
        ref_tag: Some("692b557"),
    },
];

const V0_1_4_FIXES: &[ChangeItem] = &[
    ChangeItem {
        title: "修复默认包名与模板选择异常",
        description: "修正离线打包流程中的默认包名回退逻辑以及模板工程目录选择判定问题。",
        ref_tag: Some("d5df4ea"),
    },
    ChangeItem {
        title: "修复文件选择框偶发闪退",
        description: "通过独立子进程调用系统原生文件/目录选择框，规避 Windows COM 与消息循环冲突。",
        ref_tag: Some("d5df4ea"),
    },
    ChangeItem {
        title: "校验证书与同步 applicationId",
        description: "打包前预校验签名证书并输出 MD5/SHA1/SHA256 指纹，同时同步替换 Gradle 配置中的 apk.applicationId。",
        ref_tag: Some("03c0495"),
    },
];

pub const CURRENT_RELEASE: ReleaseNotes = ReleaseNotes {
    version: APP_VERSION,
    released_at: "2026-12-31",
    summaries: &[
        "v0.1.4 新增 Android 权限与硬件特性自动同步、应用内更新内容弹窗，以及基于 GitHub Releases 的在线检查更新与一键自更新能力。",
        "同时汇总近期稳定性修复（默认包名回退、模板目录选择、文件选择框独立子进程防闪退等）。升级后本弹窗仅自动显示一次，之后可点击右上角版本号随时查看。",
    ],
    sections: &[
        ChangeSection {
            kind: ChangeKind::Feature,
            items: V0_1_4_FEATURES,
        },
        ChangeSection {
            kind: ChangeKind::Fix,
            items: V0_1_4_FIXES,
        },
    ],
};
