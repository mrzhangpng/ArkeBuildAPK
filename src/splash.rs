use anyhow::{Context, Result};
use image::imageops::FilterType;
use image::{Rgba, RgbaImage};
use std::fs;
use std::path::{Path, PathBuf};
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::Format;
use swash::FontRef;

const INNER_W: u32 = 720;
const INNER_H: u32 = 900;
const IMG_W: u32 = INNER_W + 2;
const IMG_H: u32 = INNER_H + 2;
const ICON_SIZE: u32 = 216;
const ICON_RADIUS: f32 = 44.0;
const MAX_TEXT_WIDTH: f32 = 600.0;

const DRAWABLE_DIRS: &[&str] = &[
    "drawable",
    "drawable-mdpi",
    "drawable-hdpi",
    "drawable-xhdpi",
    "drawable-xxhdpi",
    "drawable-xxxhdpi",
];

const SPLASH_FILENAMES: &[&str] = &[
    "splash.png",
    "splash.9.png",
    "splash.jpg",
    "splash.jpeg",
    "splash.webp",
    "splash.xml",
];

/// 清理模板 res 下所有旧开屏资源，避免残留 HBuilder 默认图或与 .9.png 同名冲突
pub fn clean_existing_splash_files(app_module: &Path) -> Result<()> {
    let res_dir = app_module.join("src").join("main").join("res");
    for folder in DRAWABLE_DIRS {
        let dir = res_dir.join(folder);
        if !dir.exists() {
            continue;
        }
        for name in SPLASH_FILENAMES {
            let candidate = dir.join(name);
            if candidate.exists() {
                let _ = fs::remove_file(&candidate);
            }
        }
    }
    Ok(())
}

/// 替换自定义开屏图（自动识别 .9.png 与普通图片，并清理同名冲突文件）
pub fn apply_custom_splash(
    app_module: &Path,
    splash_src: &Path,
    source_label: &str,
    log: &mut impl FnMut(String),
) -> Result<()> {
    clean_existing_splash_files(app_module)?;
    let dir = app_module
        .join("src")
        .join("main")
        .join("res")
        .join("drawable-xxhdpi");
    fs::create_dir_all(&dir)?;

    let file_name = splash_src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if file_name.ends_with(".9.png") {
        let target = dir.join("splash.9.png");
        fs::copy(splash_src, &target)?;
        log(format!(
            "已同步{source_label} (splash.9.png): {}",
            splash_src.display()
        ));
    } else {
        let target = dir.join("splash.png");
        if let Ok(img) = image::open(splash_src) {
            img.save(&target)?;
        } else {
            fs::copy(splash_src, &target)?;
        }
        log(format!(
            "已同步{source_label} (splash.png): {}",
            splash_src.display()
        ));
    }
    Ok(())
}

/// 自动生成 HBuilderX 风格「白底 + 应用图标 + 应用名称」的 .9.png 通用开屏页
pub fn generate_common_splash(
    app_module: &Path,
    icon_path: Option<&Path>,
    app_name: &str,
    log: &mut impl FnMut(String),
) -> Result<()> {
    clean_existing_splash_files(app_module)?;
    let dir = app_module
        .join("src")
        .join("main")
        .join("res")
        .join("drawable-xxhdpi");
    fs::create_dir_all(&dir)?;

    let target = dir.join("splash.9.png");
    let has_icon = render_common_splash_nine_patch(icon_path, app_name, &target)?;

    let icon_desc = if has_icon { "应用图标" } else { "纯文字" };
    log(format!(
        "已自动生成「白底 + {icon_desc}/名称」通用开屏页 (splash.9.png): {}",
        app_name.trim()
    ));
    Ok(())
}

/// 渲染并保存 722x902 的 Android Nine-Patch 通用开屏图（内部有效画布 720x900）
pub fn render_common_splash_nine_patch(
    icon_path: Option<&Path>,
    app_name: &str,
    output_path: &Path,
) -> Result<bool> {
    let mut canvas = RgbaImage::from_pixel(IMG_W, IMG_H, Rgba([0, 0, 0, 0]));

    // 1. 填充内部纯白画布 (1..=INNER_W, 1..=INNER_H)
    for y in 1..=INNER_H {
        for x in 1..=INNER_W {
            canvas.put_pixel(x, y, Rgba([255, 255, 255, 255]));
        }
    }

    // 2. 写入 Android .9.png 外框 1px 拉伸标记（严格仅在纯白留白区拉伸，防止图标与文字变形）
    let black = Rgba([0, 0, 0, 255]);
    // 顶部横边：左右对称各 32px 纯白区域等比拉伸 -> 任意宽高比始终水平居中
    for x in 1..=32 {
        canvas.put_pixel(x, 0, black);
    }
    for x in (INNER_W - 31)..=INNER_W {
        canvas.put_pixel(x, 0, black);
    }
    // 左侧竖边：上方 200px 与下方 280px 纯白区域按 42:58 拉伸 -> 视觉略偏上居中
    for y in 1..=200 {
        canvas.put_pixel(0, y, black);
    }
    for y in 621..=INNER_H {
        canvas.put_pixel(0, y, black);
    }

    let trimmed_name = app_name.trim();

    // 3. 绘制圆角应用图标（带极淡描边，白色底图标也有清晰轮廓）
    let mut icon_drawn = false;
    let icon_x = 1 + (INNER_W - ICON_SIZE) / 2;
    let icon_y = if trimmed_name.is_empty() {
        1 + (INNER_H - ICON_SIZE) / 2
    } else {
        1 + 260
    };

    if let Some(path) = icon_path {
        if let Ok(raw_img) = image::open(path) {
            let resized = raw_img
                .resize_exact(ICON_SIZE, ICON_SIZE, FilterType::Lanczos3)
                .to_rgba8();
            draw_rounded_icon(&mut canvas, &resized, icon_x, icon_y, ICON_RADIUS);
            icon_drawn = true;
        }
    }

    // 4. 绘制居中应用名称
    if !trimmed_name.is_empty() {
        let text_center_x = 1.0 + (INNER_W as f32) / 2.0;
        let text_top_y = if icon_drawn {
            (icon_y + ICON_SIZE + 44) as f32
        } else {
            1.0 + 420.0
        };
        draw_centered_text(&mut canvas, trimmed_name, text_center_x, text_top_y);
    }

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    canvas
        .save(output_path)
        .with_context(|| format!("保存通用开屏图失败: {}", output_path.display()))?;

    Ok(icon_drawn)
}

fn draw_rounded_icon(
    canvas: &mut RgbaImage,
    icon: &RgbaImage,
    dst_x: u32,
    dst_y: u32,
    radius: f32,
) {
    let w = icon.width() as f32;
    let h = icon.height() as f32;
    let half_w = w / 2.0;
    let half_h = h / 2.0;

    for py in 0..icon.height() {
        for px in 0..icon.width() {
            let cx = (px as f32 + 0.5) - half_w;
            let cy = (py as f32 + 0.5) - half_h;
            let sdf = rounded_box_sdf(cx, cy, half_w - radius, half_h - radius, radius);

            // 1px 平滑抗锯齿边缘
            let mask_alpha = (0.5 - sdf).clamp(0.0, 1.0);
            if mask_alpha <= 0.0 {
                continue;
            }

            let src = icon.get_pixel(px, py);
            let src_a = (src[3] as f32 / 255.0) * mask_alpha;
            let tx = dst_x + px;
            let ty = dst_y + py;
            if tx >= 1 && tx <= INNER_W && ty >= 1 && ty <= INNER_H {
                blend_pixel(canvas, tx, ty, src[0], src[1], src[2], src_a);

                // 极轻的圆角内描边，防止白底图标融进白背景
                if sdf >= -1.2 && sdf <= 0.0 {
                    let border_a = (0.06 * mask_alpha).clamp(0.0, 1.0);
                    blend_pixel(canvas, tx, ty, 0, 0, 0, border_a);
                }
            }
        }
    }
}

fn rounded_box_sdf(x: f32, y: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = x.abs() - bx;
    let qy = y.abs() - by;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

fn blend_pixel(canvas: &mut RgbaImage, x: u32, y: u32, r: u8, g: u8, b: u8, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let dst = canvas.get_pixel(x, y);
    let inv = 1.0 - a;
    let nr = (r as f32 * a + dst[0] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    let ng = (g as f32 * a + dst[1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    let nb = (b as f32 * a + dst[2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    canvas.put_pixel(x, y, Rgba([nr, ng, nb, 255]));
}

fn load_system_font_bytes() -> Option<Vec<u8>> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    let fonts_dir = PathBuf::from(windir).join("Fonts");
    let candidates = [
        "msyh.ttc",
        "msyhbd.ttc",
        "msyh.ttf",
        "simhei.ttf",
        "Deng.ttf",
        "simsun.ttc",
        "segoeui.ttf",
        "arial.ttf",
    ];
    for name in candidates {
        let p = fonts_dir.join(name);
        if p.exists() {
            if let Ok(bytes) = fs::read(&p) {
                if FontRef::from_index(&bytes, 0).is_some() {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

fn draw_centered_text(canvas: &mut RgbaImage, text: &str, center_x: f32, top_y: f32) {
    let Some(font_bytes) = load_system_font_bytes() else {
        return;
    };
    let Some(font) = FontRef::from_index(&font_bytes, 0) else {
        return;
    };

    let charmap = font.charmap();
    let glyphs: Vec<u16> = text.chars().map(|ch| charmap.map(ch)).collect();
    if glyphs.is_empty() {
        return;
    }

    let letter_spacing = 1.5f32;
    let measure = |size: f32| -> f32 {
        let gm = font.glyph_metrics(&[]).scale(size);
        let mut total = 0.0f32;
        for (i, &gid) in glyphs.iter().enumerate() {
            total += gm.advance_width(gid);
            if i + 1 < glyphs.len() {
                total += letter_spacing;
            }
        }
        total
    };

    let mut font_size = 54.0f32;
    let mut total_w = measure(font_size);
    if total_w > MAX_TEXT_WIDTH && total_w > 0.0 {
        font_size = (font_size * (MAX_TEXT_WIDTH / total_w)).max(24.0);
        total_w = measure(font_size);
    }

    let metrics = font.metrics(&[]).scale(font_size);
    let baseline_y = top_y + metrics.ascent;
    let gm = font.glyph_metrics(&[]).scale(font_size);

    let mut ctx = ScaleContext::new();
    let mut scaler = ctx.builder(font).size(font_size).hint(true).build();
    let mut pen_x = center_x - total_w / 2.0;

    // 稳重的深炭灰 (#222222)，视觉质感贴近 HBuilderX 通用启动页
    let (tr, tg, tb) = (34u8, 34u8, 34u8);

    for (i, &gid) in glyphs.iter().enumerate() {
        if let Some(img) = Render::new(&[Source::Outline])
            .format(Format::Alpha)
            .render(&mut scaler, gid)
        {
            let gx0 = pen_x.round() as i32 + img.placement.left;
            let gy0 = baseline_y.round() as i32 - img.placement.top;
            let gw = img.placement.width as i32;
            let gh = img.placement.height as i32;

            for row in 0..gh {
                let py = gy0 + row;
                if py < 1 || py > INNER_H as i32 {
                    continue;
                }
                for col in 0..gw {
                    let px = gx0 + col;
                    if px < 1 || px > INNER_W as i32 {
                        continue;
                    }
                    let cov = img.data[(row * gw + col) as usize];
                    if cov > 0 {
                        blend_pixel(
                            canvas,
                            px as u32,
                            py as u32,
                            tr,
                            tg,
                            tb,
                            cov as f32 / 255.0,
                        );
                    }
                }
            }
        }
        pen_x += gm.advance_width(gid);
        if i + 1 < glyphs.len() {
            pen_x += letter_spacing;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_nine_patch_borders() {
        let out = std::env::temp_dir().join("hbx_test_splash.9.png");
        let _ = fs::remove_file(&out);
        let res = render_common_splash_nine_patch(None, "EasyMES 易执行", &out);
        assert!(res.is_ok());

        let img = image::open(&out).unwrap().to_rgba8();
        assert_eq!(img.width(), IMG_W);
        assert_eq!(img.height(), IMG_H);

        // 四个角必须完全透明
        for (x, y) in [(0, 0), (IMG_W - 1, 0), (0, IMG_H - 1), (IMG_W - 1, IMG_H - 1)] {
            assert_eq!(img.get_pixel(x, y)[3], 0);
        }
        // 外框 1px 只能是纯透明或纯黑
        for x in 0..IMG_W {
            for y in [0, IMG_H - 1] {
                let p = *img.get_pixel(x, y);
                assert!(p == Rgba([0, 0, 0, 0]) || p == Rgba([0, 0, 0, 255]));
            }
        }
        for y in 0..IMG_H {
            for x in [0, IMG_W - 1] {
                let p = *img.get_pixel(x, y);
                assert!(p == Rgba([0, 0, 0, 0]) || p == Rgba([0, 0, 0, 255]));
            }
        }
        // 顶部和左侧至少有拉伸标记
        assert_eq!(*img.get_pixel(10, 0), Rgba([0, 0, 0, 255]));
        assert_eq!(*img.get_pixel(0, 100), Rgba([0, 0, 0, 255]));

        // 拉伸区域内部必须是纯白（确保任意比例拉伸不畸变）
        assert_eq!(*img.get_pixel(10, 450), Rgba([255, 255, 255, 255]));
        assert_eq!(*img.get_pixel(IMG_W - 10, 450), Rgba([255, 255, 255, 255]));
        assert_eq!(*img.get_pixel(360, 100), Rgba([255, 255, 255, 255]));
        assert_eq!(*img.get_pixel(360, IMG_H - 100), Rgba([255, 255, 255, 255]));

        // 文字区域应有非白色像素渲染（验证系统字体成功绘制）
        let mut dark_text_pixels = 0usize;
        for y in 400..520 {
            for x in 100..620 {
                let p = img.get_pixel(x, y);
                if p[0] < 200 && p[1] < 200 && p[2] < 200 {
                    dark_text_pixels += 1;
                }
            }
        }
        assert!(dark_text_pixels > 100, "expected rendered text pixels, got {dark_text_pixels}");

        let _ = fs::remove_file(&out);
    }
}
