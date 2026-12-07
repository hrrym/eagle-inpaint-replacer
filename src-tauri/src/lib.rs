pub mod candidates;
mod commands;
pub mod config;
pub mod eagle;
pub mod error;
pub mod imaging;
pub mod nai;
pub mod replacer;
pub mod state;

use config::{ConfigStore, Credentials};
use std::{path::PathBuf, sync::Arc};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

fn app_state(directory: PathBuf) -> error::Result<state::AppState> {
    let legacy = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join("config.json")));
    let config = ConfigStore::open(directory.join("config.json"), legacy.as_deref())?;
    let eagle = eagle::Eagle::new(&config.get().eagle_url)?;
    let credentials = Credentials::new(
        std::env::var("NAI_API_TOKEN").ok(),
        Box::new(config::WindowsTokenStore),
    )?;
    state::AppState::new(
        eagle,
        Arc::new(nai::NovelAIV5Backend::production()?),
        config,
        credentials,
        directory.join("nai-cache"),
    )
}

pub fn app_navigation(url: &tauri::Url) -> bool {
    url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            (url.scheme(), url.host_str()),
            ("http", Some("tauri.localhost")) | ("tauri", Some("localhost"))
        )
}

pub fn run() {
    use commands::*;

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let directory = app.path().config_dir()?.join("eagle-inpaint-replacer");
            let state = app_state(directory.clone())
                .map_err(|_| std::io::Error::other("Unable to initialize native configuration"))?;
            app.manage(Arc::new(state));
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Eagle Inpaint Replacer")
                .inner_size(1200.0, 800.0)
                .data_directory(directory.join("webview"))
                .on_navigation(app_navigation)
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_folders,
            list_items,
            get_item_image,
            get_item_metadata,
            get_nai_status,
            update_nai_settings,
            estimate_inpaint,
            generate_inpaint,
            get_candidate_image,
            apply_candidate,
            discard_candidates,
            undo_item,
            get_app_config,
            set_backup_dir,
            choose_backup_dir,
            set_nai_token,
            clear_nai_token,
        ])
        .run(tauri::generate_context!())
        .expect("Could not run Eagle Inpaint Replacer");
}
