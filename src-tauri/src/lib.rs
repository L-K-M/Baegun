mod commands;
mod ipc_policy;
mod secrets;
mod system_colors;
mod updates;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(commands::ConversionControl::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            commands::convert_book,
            commands::convert_pdf,
            commands::cancel_conversion,
            commands::is_directory,
            commands::api_key_status,
            commands::store_api_key,
            commands::clear_api_key,
            commands::estimate_inputs,
            commands::list_books,
            commands::get_system_colors,
            commands::open_output_folder,
            updates::check_self_update,
            updates::open_release_url
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
