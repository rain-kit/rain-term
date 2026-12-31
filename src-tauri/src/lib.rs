#[macro_use]
pub mod i18n;
pub mod app;
pub mod commands;
pub mod config;
pub mod core;
pub mod error;
pub mod events;
pub mod logging;
pub mod menu;
pub mod model;
pub mod secrets;
pub mod service;
pub mod store;
pub mod tray;
pub mod update;
pub mod util;
pub mod window;

use tauri_plugin_autostart::MacosLauncher;
use tracing::{info, warn};

pub fn run() {
    let data_dir = config::default_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let (config_file, cfg_err) = config::ConfigFile::open(&data_dir);
    let cfg = config_file.effective();
    i18n::set(&cfg.ui.language);
    logging::init(&data_dir.join("logs"), &cfg.system.log_level);
    if let Some(e) = cfg_err {
        warn!(err = %e, "读取配置失败，使用默认配置");
    }
    info!(version = env!("CARGO_PKG_VERSION"), data_dir = %data_dir.display(), "程序启动");

    let builder = tauri::Builder::default()
        // 必须最先注册：重复启动时把已运行实例的窗口显示出来。
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            window::show_main(app)
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::tunnel::tunnel_list,
            commands::tunnel::tunnel_get,
            commands::tunnel::tunnel_save,
            commands::tunnel::tunnel_duplicate,
            commands::tunnel::tunnel_delete,
            commands::tunnel::tunnel_reorder,
            commands::tunnel::tunnel_start,
            commands::tunnel::tunnel_stop,
            commands::tunnel::tunnel_start_all,
            commands::tunnel::tunnel_stop_all,
            commands::tunnel::tunnel_conn_list,
            commands::tunnel::tunnel_conn_close,
            commands::tunnel::tunnel_conn_close_all,
            commands::tunnel::tunnel_speed_start,
            commands::tunnel::tunnel_speed_cancel,
            commands::tunnel::tunnel_traffic_current,
            commands::tunnel::tunnel_traffic_history,
            commands::tunnel::tunnel_traffic_usage,
            commands::tunnel::log_list,
            commands::tunnel::log_clear,
            commands::tunnel::open_log_dir,
            commands::conn::conn_list,
            commands::conn::conn_get,
            commands::conn::conn_save,
            commands::conn::conn_duplicate,
            commands::conn::conn_use_direct,
            commands::conn::conn_delete,
            commands::conn::conn_reorder,
            commands::conn::conn_move,
            commands::conn::conn_test,
            commands::conn::conn_export,
            commands::conn::conn_import_pick,
            commands::conn::conn_import,
            commands::conn::conn_import_dir,
            commands::conn::conn_import_moba,
            commands::conn::conn_import_ssh_config,
            commands::conn::conn_import_xshell,
            commands::conn::conn_import_securecrt,
            commands::conn::conn_import_putty,
            commands::conn::conn_import_winscp,
            commands::conn::conn_import_mremoteng,
            commands::conn::conn_import_tabby,
            commands::conn::conn_import_windterm,
            commands::conn::conn_import_electerm,
            commands::keys::key_list,
            commands::keys::key_import,
            commands::keys::key_rename,
            commands::keys::key_delete,
            commands::keys::key_read_file,
            commands::accounts::account_list,
            commands::accounts::account_save,
            commands::accounts::account_delete,
            commands::ssh::hostkey_pending,
            commands::ssh::hostkey_answer,
            commands::ssh::session_open,
            commands::ssh::session_write,
            commands::ssh::session_resize,
            commands::ssh::session_ack,
            commands::ssh::session_ping,
            commands::ssh::session_close,
            commands::ssh::session_close_all,
            commands::monitor::monitor_open,
            commands::monitor::monitor_close,
            commands::docker::docker_detect,
            commands::docker::docker_list,
            commands::docker::docker_images,
            commands::docker::docker_action,
            commands::docker::docker_compose_action,
            commands::docker::docker_pull,
            commands::docker::docker_push,
            commands::docker::docker_transfer_cancel,
            commands::docker::docker_registry_logins,
            commands::docker::docker_logs_open,
            commands::docker::docker_logs_close,
            commands::docker::docker_recreate_plan,
            commands::docker::docker_recreate_run,
            commands::docker::docker_recreate_cancel,
            commands::docker::docker_compose_plan,
            commands::docker::docker_compose_run,
            commands::docker::docker_image_tags,
            commands::docker::docker_image_update,
            commands::rdp::rdp_open,
            commands::rdp::rdp_input,
            commands::rdp::rdp_ctrl_alt_del,
            commands::rdp::rdp_release_all,
            commands::rdp::rdp_resize,
            commands::rdp::rdp_clipboard,
            commands::rdp::rdp_frame,
            commands::rdp::rdp_close,
            commands::rdp::rdp_upload,
            commands::rdp::rdp_download,
            commands::rdp::rdp_cancel_transfer,
            commands::rdp::rdp_set_share_dir,
            commands::rdp::rdp_pick_share_dir,
            commands::rdp::rdp_pick_upload_dir,
            commands::rdp::rdp_open_dir,
            commands::sftp::sftp_open,
            commands::sftp::sftp_list,
            commands::sftp::sftp_mkdir,
            commands::sftp::sftp_rename,
            commands::sftp::sftp_remove,
            commands::sftp::sftp_preview,
            commands::sftp::sftp_save,
            commands::sftp::sftp_dir_size,
            commands::sftp::sftp_cancel_dir_size,
            commands::sftp::sftp_du_supported,
            commands::sftp::sftp_auto_sizes,
            commands::sftp::sftp_upload,
            commands::sftp::sftp_download,
            commands::sftp::sftp_archive_tools,
            commands::sftp::sftp_compress,
            commands::sftp::sftp_extract,
            commands::sftp::sftp_cancel,
            commands::sftp::sftp_log_open,
            commands::sftp::sftp_log_close,
            commands::sftp::sftp_close,
            commands::sftp::pick_upload_files,
            commands::sftp::pick_download_dir,
            commands::settings::settings_get,
            commands::settings::settings_save,
            commands::settings::settings_set_autolaunch,
            commands::settings::proxy_save,
            commands::settings::proxy_test,
            commands::settings::font_list,
            commands::settings::open_url,
            commands::workspace::workspace_get,
            commands::workspace::workspace_take_open_requests,
            commands::workspace::workspace_close_ready,
            commands::workspace::workspace_show,
            commands::workspace::workspace_finish_close,
            commands::workspace::workspace_save_tabs,
            commands::workspace::workspace_touch,
            commands::update::update_status,
            commands::update::update_check,
            commands::update::update_take_open_request,
            commands::update::update_install,
            commands::update::open_release_page,
        ])
        .on_window_event(window::on_window_event)
        .setup(move |app| app::setup(app, data_dir, cfg, config_file));

    menu::attach(builder)
        .build(tauri::generate_context!())
        .expect("启动失败")
        .run(app::on_run_event);
}
