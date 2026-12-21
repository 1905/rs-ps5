use gpui::RenderImage;
use image::{DynamicImage, Frame};
use ps5_captures::Capture;
use std::{path::PathBuf, sync::Arc, time::SystemTime};

pub type Key = (PathBuf, SystemTime);
#[derive(Clone, Default)]
pub struct Thumbnail {
    pub pixels: Option<Arc<RenderImage>>,
    pub duration: Option<String>,
}
pub fn render(image: DynamicImage) -> Arc<RenderImage> {
    let mut buffer = image.into_rgba8();
    for pixel in buffer.pixels_mut() {
        pixel.0.swap(0, 2)
    }
    Arc::new(RenderImage::new(vec![Frame::new(buffer)]))
}

pub fn decode(c: &Capture) -> Thumbnail {
    let Ok(dir) = tempfile::tempdir() else {
        return Thumbnail::default();
    };
    let jpeg = dir.path().join("thumb.jpg");
    #[cfg(target_os = "macos")]
    let seconds = ps5_captures::platform::preview(&c.path, &jpeg, c.video()).unwrap_or_default();
    #[cfg(not(target_os = "macos"))]
    let seconds = if c.video() { extract(c, &jpeg) } else { 0. };
    let mut image = image::open(&jpeg).ok();
    if image.is_none() && !c.video() {
        image = image::open(&c.path).ok().map(|img| img.thumbnail(768, 768));
    }
    Thumbnail {
        pixels: image.map(render),
        duration: (seconds > 0. && seconds.is_finite()).then(|| {
            let s = seconds.round() as u64;
            if s >= 3600 {
                format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
            } else {
                format!("{}:{:02}", s / 60, s % 60)
            }
        }),
    }
}

#[cfg(not(target_os = "macos"))]
fn extract(c: &Capture, jpeg: &std::path::Path) -> f64 {
    use std::process::{Command, Stdio};
    use wait_timeout::ChildExt;
    let Some(ffmpeg) = ps5_captures::platform::ffmpeg() else {
        return 0.;
    };
    let seconds = Command::new(ffmpeg.with_file_name("ffprobe"))
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(&c.path)
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<f64>()
                .ok()
        })
        .unwrap_or(0.);
    if let Ok(mut child) = Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-ss",
            &(seconds / 2.).min(3.).to_string(),
            "-i",
        ])
        .arg(&c.path)
        .args(["-frames:v", "1", "-vf", "scale=640:-1", "-threads", "1"])
        .arg(jpeg)
        .stderr(Stdio::null())
        .spawn()
        && !matches!(
            child.wait_timeout(std::time::Duration::from_secs(30)),
            Ok(Some(_))
        )
    {
        let _ = child.kill();
        let _ = child.wait();
    }
    seconds
}
