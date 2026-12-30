# ArkeBuildAPK — HBuilderX 风格本地打包工具

基于 **Rust + GPUI + gpui-component** 打造的 Android 本地离线打包桌面工具，界面与配置项贴近 **HBuilderX 原生 App 打包窗口**，并针对 `uni-app / unibest` 项目做了全自动简化。

## 核心特性

1. **自动读取项目 `manifest.json`**：选择项目目录后，自动读取应用名称、`appid`、`versionName`、`versionCode` 与 `icons.android` 多分辨率图标，无需手工重填。
2. **对标 HBuilderX 的核心配置**：主界面只需关注与 HBuilderX 一致的核心项：
   - **Android 包名**（默认按 `uni.app.UNI<AppID>` 自动推导）
   - **DCloud AppKey**（离线打包必填，填一次永久记住）
   - **证书模式**：`使用自有证书`（证书文件 / 证书库密码 / 证书别名 / 私钥密码，私钥密码留空默认同库密码；支持一键生成证书）或 `使用公共测试证书`
   - **打包类型**：`打正式包 (Release)` / `打调试测试包 (Debug)`
   - **前端资源**：`自动编译源码 (pnpm build:app)` 或 `直接复用已有 dist/build/app`
3. **一次初始化离线 SDK**：仅首次需要下载 DCloud 官方 Android 离线 SDK，在工具中直接选择 `.zip` 压缩包即可自动解压并初始化内置模板工程，之后日常打包直接点右下角 **「打包 (P)」** 即可。

## 运行与编译

```powershell
# 直接运行
cargo run

# 编译发布版单文件 exe（位于 target/release/hbx-apk-packer.exe）
cargo build --release
```
