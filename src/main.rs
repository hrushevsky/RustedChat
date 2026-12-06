use anyhow::{Context, Result};
use rustedchat::config::{Config, config_path};
use rustedchat::ui::ChatApp;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    // Logs go to stderr. Request headers (and therefore API keys) are never logged.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("rustedchat=info")),
        )
        .with_writer(std::io::stderr)
        .init();

    // The app used to be called llm-gui-rs: bring its chats and settings along.
    for moved in rustedchat::paths::move_old_folders() {
        tracing::info!("moved {moved}");
    }

    let path = config_path().context("locating the config file")?;
    let config = Config::load_or_create(&path)
        .with_context(|| format!("loading config {}", path.display()))?;
    tracing::info!(config = %path.display(), providers = config.providers.len(), "config loaded");

    // The tokio runtime lives on background threads; egui owns the main thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("rustedchat-io")
        .build()
        .context("starting the async runtime")?;
    let handle = runtime.handle().clone();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("RustedChat")
        // Must match the .desktop file name so the shell shows the right icon.
        .with_app_id("rustedchat")
        .with_inner_size([1100.0, 760.0])
        .with_min_inner_size([720.0, 420.0]);
    if let Some(icon) = rustedchat::icon::window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "RustedChat",
        options,
        Box::new(move |cc| Ok(Box::new(ChatApp::new(cc, handle, config, path)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}
