//! A developer aid: `RUSTEDCHAT_SCREENSHOT=out.png rustedchat` starts the app,
//! waits a few seconds for the models and memory to load, saves a picture of the
//! app's own window (what egui drew, never the desktop around it) and quits.
//! `RUSTEDCHAT_THEME=light|dark` picks the theme for that run without saving it,
//! and `RUSTEDCHAT_MODE=chat|code` the mode (also without saving).
//! `RUSTEDCHAT_OPEN=changes` opens the Changes window with a few demo changes
//! made in a temporary folder (the real project is never touched), and
//! `RUSTEDCHAT_OPEN=search:word` types `word` into the chat search box, and
//! `RUSTEDCHAT_OPEN=palette` (or `palette:word`) opens the command palette.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Time the app gets to load things before the picture is taken.
const SETTLE: Duration = Duration::from_secs(5);
/// Give up (and quit) if no picture arrives by then.
const GIVE_UP: Duration = Duration::from_secs(25);

pub struct Plan {
    path: PathBuf,
    started: Instant,
    requested: bool,
    theme: Option<crate::prefs::Theme>,
    themed: bool,
}

impl Plan {
    /// From the environment; `None` in normal use.
    pub fn from_env() -> Option<Plan> {
        Self::from_values(
            std::env::var_os("RUSTEDCHAT_SCREENSHOT"),
            std::env::var("RUSTEDCHAT_THEME").ok().as_deref(),
        )
    }

    fn from_values(path: Option<std::ffi::OsString>, theme: Option<&str>) -> Option<Plan> {
        let path = PathBuf::from(path.filter(|p| !p.is_empty())?);
        let theme = match theme.map(str::to_lowercase).as_deref() {
            Some("light") => Some(crate::prefs::Theme::Light),
            Some("dark") => Some(crate::prefs::Theme::Dark),
            _ => None,
        };
        Some(Plan {
            path,
            started: Instant::now(),
            requested: false,
            theme,
            themed: false,
        })
    }

    /// `Some(true)` for `RUSTEDCHAT_MODE=code`, `Some(false)` for `chat`.
    pub fn mode_from_env() -> Option<bool> {
        match std::env::var("RUSTEDCHAT_MODE")
            .ok()?
            .to_lowercase()
            .as_str()
        {
            "code" => Some(true),
            "chat" => Some(false),
            _ => None,
        }
    }

    /// The window to open for the picture (`RUSTEDCHAT_OPEN`), lower case.
    pub fn open_from_env() -> Option<String> {
        std::env::var("RUSTEDCHAT_OPEN")
            .ok()
            .map(|v| v.trim().to_lowercase())
            .filter(|v| !v.is_empty())
    }

    /// The theme asked for with `RUSTEDCHAT_THEME`, if any.
    pub fn theme(&self) -> Option<crate::prefs::Theme> {
        self.theme
    }

    /// Called every frame: applies the theme once, takes the picture when it is time.
    pub fn tick(&mut self, ctx: &egui::Context) {
        if !self.themed {
            self.themed = true;
            if let Some(theme) = self.theme {
                ctx.set_theme(theme.preference());
            }
        }
        let age = self.started.elapsed();
        if age >= GIVE_UP {
            eprintln!("screenshot: gave up after {GIVE_UP:?}");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if age >= SETTLE && !self.requested {
            self.requested = true;
            let path = self.path.clone();
            let done = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                egui::ScreenshotCallback::new(move |image| {
                    match save_png(&path, &image) {
                        Ok(()) => eprintln!("screenshot: saved {}", path.display()),
                        Err(e) => eprintln!("screenshot: {e}"),
                    }
                    done.send_viewport_cmd(egui::ViewportCommand::Close);
                    done.request_repaint();
                }),
            ));
        }
        // Frames only come when something asks for them.
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

/// Writes the image as an RGBA PNG.
pub fn save_png(path: &Path, image: &Arc<egui::ColorImage>) -> Result<(), String> {
    let [width, height] = image.size;
    let file = std::fs::File::create(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
    writer.write_image_data(&bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_happens_without_the_variable() {
        assert!(Plan::from_values(None, None).is_none());
        assert!(Plan::from_values(Some("".into()), Some("dark")).is_none());
        let plan = Plan::from_values(Some("/tmp/x.png".into()), Some("LIGHT")).expect("plan");
        assert_eq!(plan.theme, Some(crate::prefs::Theme::Light));
        assert_eq!(
            Plan::from_values(Some("a.png".into()), Some("odd"))
                .expect("plan")
                .theme,
            None
        );
    }

    #[test]
    fn a_picture_is_written_as_a_valid_png_with_the_same_pixels() {
        let mut image = egui::ColorImage::filled([3, 2], egui::Color32::from_rgb(10, 20, 30));
        image.pixels[4] = egui::Color32::from_rgba_unmultiplied(200, 100, 50, 255);
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("shot.png");
        save_png(&path, &Arc::new(image)).expect("saved");
        let decoder = png::Decoder::new(std::io::BufReader::new(
            std::fs::File::open(&path).expect("open"),
        ));
        let mut reader = decoder.read_info().expect("a png");
        assert_eq!((reader.info().width, reader.info().height), (3, 2));
        let mut buf = vec![0; reader.output_buffer_size().expect("size")];
        reader.next_frame(&mut buf).expect("frame");
        assert_eq!(&buf[..4], [10, 20, 30, 255]);
        assert_eq!(&buf[16..20], [200, 100, 50, 255]);
    }

    #[test]
    fn a_missing_folder_is_an_error_not_a_panic() {
        let image = Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::BLACK));
        let err = save_png(Path::new("/definitely/not/here/x.png"), &image).expect_err("fails");
        assert!(err.contains("cannot create"), "{err}");
    }
}
