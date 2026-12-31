// SPDX-License-Identifier: GPL-3.0-only
//! 由原始截图生成带点击标记的 Markdown、PDF 或纵向长图。

use std::fmt::Write as _;
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use tiny_skia::{Color, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};

use crate::editor::{Badge, BadgeStyle, Kind, Object, Point, SerialFormat, Style};
use crate::output;
use crate::render::{self, text};

use super::{SessionLog, Step};

const ACCENT: [u8; 4] = [182, 58, 36, 255];
const PAPER: Color = Color::WHITE;
const CAPTION_PAD: u32 = 16;
const CAPTION_FONT: f32 = 18.0;
const PAGE_SPACING: u32 = 12;

/// 将说明和带标记的图像副本写入会话目录。保留已导出文件上的用户编辑。
pub(crate) fn markdown(session: &SessionLog) -> Result<PathBuf, String> {
    let steps = session_steps(session)?;
    let path = session.directory.join("步骤.md");
    if path.is_file() {
        return Ok(path);
    }
    let images = session.directory.join("img");
    fs::create_dir_all(&images).map_err(|e| format!("创建图片目录失败（{e}）"))?;
    let mut guide = String::from("# 步骤\n\n");
    for step in steps {
        let filename = format!("{:04}.png", step.number);
        let target = images.join(&filename);
        if !target.is_file() {
            let png = marked_image(step)?
                .encode_png()
                .map_err(|e| format!("编码步骤图片失败（{e}）"))?;
            publish(&target, &png)?;
        }
        let indent = " ".repeat(step.number.to_string().len() + 2);
        let _ = writeln!(
            guide,
            "{}. {}\n\n{indent}![步骤 {}](img/{filename})\n",
            step.number,
            escape_markdown(&description(step)),
            step.number
        );
    }
    publish(&path, guide.as_bytes())?;
    Ok(path)
}

pub(crate) fn pdf(session: &SessionLog) -> Result<PathBuf, String> {
    let path = session.directory.join("步骤.pdf");
    if path.is_file() {
        return Ok(path);
    }
    let bytes = output::pdf::encode_generated_pages(session_steps(session)?.iter().map(captioned_page))?;
    publish(&path, &bytes)?;
    Ok(path)
}

pub(crate) fn long_image(session: &SessionLog) -> Result<Pixmap, String> {
    let steps = session_steps(session)?;
    let mut width = 0;
    let mut height = 0u32;
    for step in steps {
        let file = fs::File::open(&step.image_path).map_err(|e| e.to_string())?;
        let reader = png::Decoder::new(BufReader::new(file))
            .read_info()
            .map_err(|e| e.to_string())?;
        let (w, h) = reader.info().size();
        let (pw, _, ph) = page_layout(step, w);
        width = width.max(pw);
        height = height
            .checked_add(ph)
            .and_then(|v| v.checked_add(h))
            .and_then(|v| v.checked_add(PAGE_SPACING))
            .ok_or("步骤长图过高")?;
    }
    let height = height.checked_sub(PAGE_SPACING).ok_or("没有可导出的步骤")?;
    let mut pixmap = canvas(width, height)?;
    pixmap.fill(Color::from_rgba8(236, 234, 230, 255));
    let mut y = 0_u32;
    for step in steps {
        let page = captioned_page(step)?;
        if page.width() > width || page.height() > height.saturating_sub(y) {
            return Err("导出期间原图尺寸改变".into());
        }
        let x = (width - page.width()) / 2;
        pixmap.draw_pixmap(
            x as i32,
            y as i32,
            page.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        y += page.height() + PAGE_SPACING;
    }
    Ok(pixmap)
}

fn session_steps(session: &SessionLog) -> Result<&[Step], String> {
    if session.steps.is_empty() {
        return Err("没有可导出的步骤".into());
    }
    Ok(&session.steps)
}

fn description(step: &Step) -> String {
    let title = on_one_line(&step.window_title);
    let title = if title.is_empty() {
        on_one_line(&step.process_name)
    } else {
        title
    };
    let title = if title.is_empty() { "窗口" } else { title.as_str() };
    let name = step
        .control_name
        .as_deref()
        .map(on_one_line)
        .filter(|name| !name.is_empty());
    match name {
        Some(name) => {
            let role = step
                .control_role
                .as_deref()
                .map(on_one_line)
                .filter(|role| !role.is_empty());
            format!("点击『{name}』{}（{title}）", role.as_deref().unwrap_or("控件"))
        }
        None => format!("在『{title}』中点击"),
    }
}

fn on_one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escape_markdown(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '~') {
            result.push('\\');
        }
        result.push(ch);
    }
    result
}

fn marked_image(step: &Step) -> Result<Pixmap, String> {
    let raw = fs::read(&step.image_path).map_err(|e| format!("读取步骤 {} 原图失败（{e}）", step.number))?;
    let mut pixmap = Pixmap::decode_png(&raw).map_err(|e| format!("解码步骤 {} 原图失败（{e}）", step.number))?;
    draw_mark(&mut pixmap, step);
    Ok(pixmap)
}

fn draw_mark(pixmap: &mut Pixmap, step: &Step) {
    let (width, height) = (pixmap.width() as f32, pixmap.height() as f32);
    let x = step.point[0] as f32 - step.image_origin[0] as f32;
    let y = step.point[1] as f32 - step.image_origin[1] as f32;
    let minimum = width.min(height);
    let inside = x >= 0.0 && y >= 0.0 && x < width && y < height;
    let ring_radius = (minimum * 0.18).min(15.0);
    if inside {
        let mut builder = PathBuilder::new();
        builder.push_circle(x, y, ring_radius);
        if let Some(ring) = builder.finish() {
            for (color, width) in [([255, 255, 255, 255], 5.0), (ACCENT, 2.5)] {
                let mut paint = Paint::default();
                paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
                paint.anti_alias = true;
                let stroke = Stroke {
                    width,
                    ..Default::default()
                };
                pixmap.stroke_path(&ring, &paint, &stroke, Transform::identity(), None);
            }
        }
    }

    let mark = Badge::Num(step.number as u32);
    let font_size = (minimum * 0.28).clamp(1.0, 20.0);
    let radius = render::number_radius(font_size, mark).min(minimum * 0.5);
    let offset = radius + ring_radius + 5.0;
    let center = if inside {
        Point::new(
            badge_coordinate(x, width, radius, offset),
            badge_coordinate(y, height, radius, offset),
        )
    } else {
        Point::new((radius + 4.0).min(width * 0.5), (radius + 4.0).min(height * 0.5))
    };
    render::draw_object(
        pixmap,
        &Object {
            kind: Kind::Number {
                center,
                tip: center,
                mark,
                font_size,
                radius,
                style: BadgeStyle::OutlinedCircle,
                format: SerialFormat::Arabic,
            },
            style: Style::new(ACCENT, 2.0),
        },
    );
}

fn badge_coordinate(point: f32, length: f32, radius: f32, offset: f32) -> f32 {
    let preferred = if point + offset + radius <= length {
        point + offset
    } else {
        point - offset
    };
    preferred.clamp(radius, length - radius)
}

fn page_layout(step: &Step, image_width: u32) -> (u32, String, u32) {
    let width = image_width.max(480);
    let font = text::FontSpec::ui_medium(CAPTION_FONT);
    let caption = format!("{}. {}", step.number, description(step));
    let caption = wrap_caption(&caption, (width - CAPTION_PAD * 2) as f32, &font);
    let caption_height = text::measure(&caption, &font).1.ceil() as u32 + CAPTION_PAD * 2;
    (width, caption, caption_height)
}

fn captioned_page(step: &Step) -> Result<Pixmap, String> {
    let image = marked_image(step)?;
    let (width, caption, caption_height) = page_layout(step, image.width());
    let font = text::FontSpec::ui_medium(CAPTION_FONT);
    let height = caption_height
        .checked_add(image.height())
        .ok_or_else(|| "步骤图片过高".to_string())?;
    let mut page = canvas(width, height)?;
    page.fill(PAPER);
    text::draw(
        &mut page,
        Point::new(CAPTION_PAD as f32, CAPTION_PAD as f32),
        &caption,
        &font,
        [31, 30, 27, 255],
        Transform::identity(),
    );
    let left = (width - image.width()) / 2;
    page.draw_pixmap(
        left as i32,
        caption_height as i32,
        image.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    Ok(page)
}

fn wrap_caption(caption: &str, available: f32, font: &text::FontSpec) -> String {
    if text::measure(caption, font).0 <= available {
        return caption.to_owned();
    }
    let column_limit = (available / (CAPTION_FONT * 1.25)).floor() as usize;
    let mut wrapped = String::with_capacity(caption.len());
    for (column, ch) in caption.chars().enumerate() {
        if column != 0 && column.is_multiple_of(column_limit.max(1)) {
            wrapped.push('\n');
        }
        wrapped.push(ch);
    }
    wrapped
}

fn canvas(width: u32, height: u32) -> Result<Pixmap, String> {
    let size = tiny_skia::IntSize::from_wh(width, height).ok_or_else(|| "步骤图片尺寸无效".to_string())?;
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "步骤图片尺寸超限".to_string())?;
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|e| format!("无法分配步骤图片内存（{e}）"))?;
    data.resize(len, 0);
    Pixmap::from_vec(data, size).ok_or_else(|| "步骤图片尺寸超限".into())
}

fn publish(path: &Path, data: &[u8]) -> Result<(), String> {
    match output::atomic::publish(path, data, false) {
        Ok(_) => Ok(()),
        Err(_) if path.is_file() => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steps::MouseButton;

    fn step(number: usize, dir: &Path) -> Step {
        Step {
            number,
            timestamp_ms: 0,
            button: MouseButton::Left,
            point: [-70, 32],
            window_title: "资源管理器".into(),
            process_name: "explorer.exe".into(),
            control_name: Some("下载".into()),
            control_role: Some("按钮".into()),
            image_path: dir.join(format!("raw-{number}.png")),
            image_origin: [-100, 0],
        }
    }

    #[test]
    fn formats_control_description_and_window_fallback() {
        let mut item = step(1, Path::new(""));
        assert_eq!(description(&item), "点击『下载』按钮（资源管理器）");
        item.control_name = Some(" \r\n ".into());
        assert_eq!(description(&item), "在『资源管理器』中点击");
        item.window_title.clear();
        assert_eq!(description(&item), "在『explorer.exe』中点击");
        item.control_name = Some("打开\n[文件]".into());
        assert_eq!(
            escape_markdown(&description(&item)),
            r"点击『打开 \[文件\]』按钮（explorer.exe）"
        );
    }

    #[test]
    fn exports_all_formats_and_preserves_source_images_and_edited_markdown() {
        let directory = std::env::temp_dir().join(format!("loupe-steps-export-test-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let cleanup = TestDirectory(directory.clone());
        let steps = vec![step(1, &directory), step(2, &directory)];
        let mut raw = Pixmap::new(90, 70).unwrap();
        raw.fill(Color::BLACK);
        let raw = raw.encode_png().unwrap();
        for item in &steps {
            fs::write(&item.image_path, &raw).unwrap();
        }
        let session = SessionLog { directory, steps };

        let document = markdown(&session).unwrap();
        let guide = fs::read_to_string(&document).unwrap();
        for item in &session.steps {
            let link = format!("img/{:04}.png", item.number);
            assert!(guide.contains(&link));
            let exported = fs::read(cleanup.0.join(&link)).unwrap();
            assert_ne!(
                Pixmap::decode_png(&exported).unwrap().data(),
                Pixmap::decode_png(&raw).unwrap().data()
            );
            assert_eq!(fs::read(&item.image_path).unwrap(), raw);
        }
        fs::write(&document, "手动补充的步骤").unwrap();
        assert_eq!(markdown(&session).unwrap(), document);
        assert_eq!(fs::read_to_string(document).unwrap(), "手动补充的步骤");

        let pdf = fs::read(pdf(&session).unwrap()).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.windows(b"/Count 2".len()).any(|part| part == b"/Count 2"));
        let image = long_image(&session).unwrap();
        assert_eq!(image.width(), 480);
        assert!(image.height() > 140 + PAGE_SPACING);
        assert_eq!(fs::read(&session.steps[0].image_path).unwrap(), raw);
    }

    struct TestDirectory(PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
