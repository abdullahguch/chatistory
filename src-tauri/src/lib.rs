pub mod commands;
pub mod db;
pub mod error;
pub mod importers;
pub mod ingest;
pub mod server;
pub mod util;
pub mod vault;
pub mod watchers;

pub use error::{ChatistoryError, Result};

use std::sync::Arc;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

/// Start the Tauri desktop shell.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .manage(commands::AppState::default())
        .setup(|app| {
            #[cfg(desktop)]
            setup_tray(app.handle())?;

            let config_directory = app.path().app_config_dir().unwrap_or_else(|error| {
                eprintln!("chatistory: could not resolve the app config directory: {error}");
                std::env::temp_dir().join("chatistory")
            });

            let token = match server::load_or_create_token(&config_directory) {
                Ok(token) => token,
                Err(error) => {
                    eprintln!(
                        "chatistory: could not persist the ingest token at {}: {error}",
                        config_directory.display()
                    );
                    server::generate_token()
                }
            };

            let state = app.state::<commands::AppState>();
            let event_handle = app.handle().clone();
            let notifier: server::VaultChangedCallback = Arc::new(move || {
                let _ = event_handle.emit("chatistory:vault-updated", ());
            });
            state.set_vault_changed_notifier(Arc::clone(&notifier));
            match server::IngestServer::start_with_notifier(
                server::ServerConfig::default(),
                state.vault_handle(),
                token,
                Some(notifier),
            ) {
                Ok(ingest_server) => {
                    println!(
                        "chatistory ingest bridge listening on {}",
                        ingest_server.base_url()
                    );
                    state.install_server(ingest_server);
                }
                Err(error) => {
                    eprintln!("chatistory ingest bridge could not start: {error}");
                    state.record_server_error(error.to_string());
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }

            if let WindowEvent::CloseRequested { api, .. } = event {
                // Keep the ingest bridge alive in the tray instead of quitting.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::vault_status,
            commands::vault_create,
            commands::vault_open,
            commands::vault_close,
            commands::vault_validate,
            commands::search_messages,
            commands::list_conversations,
            commands::get_conversation,
            commands::read_asset,
            commands::export_aivault,
            commands::merge_aivault,
            commands::ingest_conversation,
            commands::ingest_server_status,
            commands::watcher_status,
            commands::bulk_import,
        ]);

    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building Chatistory");

    app.run(|app_handle, event| match event {
        RunEvent::Exit => {
            if let Some(state) = app_handle.try_state::<commands::AppState>() {
                state.stop_watchers();
                state.stop_server();
                state.close_vault();
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } if !has_visible_windows => {
            show_main_window(app_handle);
        }
        _ => {}
    });
}

#[cfg(desktop)]
fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let show = MenuItem::with_id(app, "show", "Show Chatistory", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Chatistory", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;

    let mut builder = TrayIconBuilder::with_id("chatistory-tray")
        .tooltip("Chatistory")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}

#[cfg(desktop)]
fn show_main_window(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    let _ = app.show();

    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}
