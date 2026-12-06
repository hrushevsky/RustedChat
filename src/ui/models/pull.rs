//! A model download: its progress, speed and time left, and how sizes read.

use super::*;

/// A running download, kept by the app (so closing the window does not stop it).
pub struct PullState {
    pub id: u64,
    pub provider: usize,
    pub name: String,
    pub status: String,
    pub digest: Option<String>,
    pub completed: u64,
    pub total: u64,
    pub cancel: CancellationToken,
    /// Bytes per second of the current layer (smoothed over ~1 s windows).
    pub speed: f64,
    pub(super) sample: (Instant, u64),
}

impl PullState {
    pub fn new(id: u64, provider: usize, name: String, cancel: CancellationToken) -> Self {
        Self {
            id,
            provider,
            name,
            status: "starting".into(),
            digest: None,
            completed: 0,
            total: 0,
            cancel,
            speed: 0.0,
            sample: (Instant::now(), 0),
        }
    }

    /// Records a progress line. The speed is measured per layer, over windows
    /// of at least a second, so it does not jump with every line.
    pub fn update(&mut self, status: String, digest: Option<String>, completed: u64, total: u64) {
        self.update_at(Instant::now(), status, digest, completed, total);
    }

    pub(super) fn update_at(
        &mut self,
        now: Instant,
        status: String,
        digest: Option<String>,
        completed: u64,
        total: u64,
    ) {
        if digest != self.digest {
            // A new layer starts: restart the measurement.
            self.sample = (now, completed);
            self.speed = 0.0;
        } else {
            let (then, bytes) = self.sample;
            let elapsed = now.saturating_duration_since(then).as_secs_f64();
            if elapsed >= 1.0 && completed >= bytes {
                self.speed = (completed - bytes) as f64 / elapsed;
                self.sample = (now, completed);
            }
        }
        self.status = status;
        self.digest = digest;
        self.completed = completed;
        self.total = total;
    }

    /// Progress of the current layer, when it has a known size.
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.completed as f64 / self.total as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn eta(&self) -> Option<Duration> {
        if self.total == 0 || self.speed < 1.0 || self.completed > self.total {
            return None;
        }
        Some(Duration::from_secs_f64(
            (self.total - self.completed) as f64 / self.speed,
        ))
    }
}

/// `18 556 700 761` -> `17.3 GB`
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// `3725 s` -> `1 h 2 min`, `75 s` -> `1 min 15 s`, `9 s` -> `9 s`
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, (secs % 3600) / 60),
    }
}

impl ModelsDialog {
    pub(super) fn progress(&self, ui: &mut egui::Ui, p: &PullState, action: &mut ModelsAction) {
        ui.label(RichText::new(format!("Downloading {}", p.name)).strong());
        let text = match p.fraction() {
            Some(_) => {
                let mut t = format!("{} / {}", format_bytes(p.completed), format_bytes(p.total));
                if p.speed >= 1.0 {
                    t.push_str(&format!("  -  {}/s", format_bytes(p.speed as u64)));
                }
                if let Some(eta) = p.eta() {
                    t.push_str(&format!("  -  {} left", format_duration(eta)));
                }
                t
            }
            None => p.status.clone(),
        };
        ui.add(
            egui::ProgressBar::new(p.fraction().unwrap_or(0.0))
                .text(text)
                .animate(p.fraction().is_none())
                .desired_width(ui.available_width().min(560.0)),
        );
        ui.horizontal(|ui| {
            ui.weak(&p.status);
            if ui.button("Cancel").clicked() {
                *action = ModelsAction::CancelPull;
            }
        });
        ui.weak(
            "A model is several files; the bar shows the file being downloaded. \
             The window can be closed: the download continues.",
        );
    }
}
