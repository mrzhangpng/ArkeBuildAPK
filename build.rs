fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");

    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("ProductName", "HBuilderX 极简本地打包工具");
        res.set("FileDescription", "HBuilderX 极简本地打包工具");
        if let Err(e) = res.compile() {
            panic!("编译 Windows 图标资源失败: {e}");
        }
    }
}
