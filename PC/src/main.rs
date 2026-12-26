#![windows_subsystem = "windows"]

mod clipboard;
mod config;
mod hotspot;
mod network;
mod server;
mod settings_ui;
mod updater;
mod win_integration;

use base64::Engine;
use clipboard::{start_clipboard_listener, ClipboardGuard, ClipboardPayload};
use config::{generate_pin, AppConfig, HTTP_PORT, IPC_PORT};
use network::{collect_network_info, run_udp_discovery_responder, start_mdns_advertiser};
use server::{build_router, ConnectionStatus, SharedState, WsEvent};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use win_integration::{
    is_autostart_enabled, open_folder_in_explorer, pick_files_dialog,
    register_explorer_context_menu, set_autostart, show_pin_dialog, to_wide,
};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostQuitMessage, PostThreadMessageW, TranslateMessage, MSG,
    WM_APP, WM_HOTKEY,
};

const HOTKEY_SEND_ID: i32 = 1;

const EMBEDDED_ICON_PNG: &[u8] = include_bytes!("../assets/icon_64.png");

fn load_tray_icon() -> Icon {
    let decoder = png::Decoder::new(Cursor::new(EMBEDDED_ICON_PNG));
    let mut reader = decoder.read_info().expect("Valid PNG icon");
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("PNG frame");
    let rgba = buf[..info.buffer_size()].to_vec();
    Icon::from_rgba(rgba, info.width, info.height).expect("Tray icon")
}

/// Extracts file/folder paths from CLI args (supports both `--send <paths...>` and direct `<paths...>`).
fn extract_cli_send_paths() -> Vec<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Vec::new();
    }
    let slice = if args[0] == "--send" {
        &args[1..]
    } else {
        &args[..]
    };
    slice
        .iter()
        .filter(|p| !p.starts_with("--") && PathBuf::from(p).exists())
        .cloned()
        .collect()
}

/// Forwards file paths to an already-running QuickDrop tray daemon over loopback IPC (`127.0.0.1:53319`)
/// and waits for the `"OK"` acknowledgment so the socket is never reset before delivery.
fn try_forward_via_ipc(cfg: &AppConfig, paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let payload = serde_json::json!({
        "secret": cfg.local_secret,
        "paths": paths
    })
    .to_string();

    for _ in 0..4 {
        if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", IPC_PORT)) {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(3)));
            if stream.write_all(payload.as_bytes()).is_ok()
                && stream.write_all(b"\n").is_ok()
                && stream.flush().is_ok()
            {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && line.trim() == "OK" {
                    return true;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    false
}

/// Runs the Single-Instance local loopback IPC server (`127.0.0.1:53319`) inside the tray daemon.
async fn run_local_ipc_server(state: Arc<SharedState>) {
    let addr = SocketAddr::from(([127, 0, 0, 1], IPC_PORT));
    let Ok(listener) = tokio::net::TcpListener::bind(addr).await else {
        return;
    };
    loop {
        let Ok((socket, _)) = listener.accept().await else {
            continue;
        };
        let st = state.clone();
        tokio::spawn(async move {
            let (read_half, mut write_half) = socket.into_split();
            let mut reader = tokio::io::BufReader::new(read_half);
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_ok() {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(line.trim()) {
                    let expected = st.config.lock().unwrap().local_secret.clone();
                    let secret_ok = val.get("secret").and_then(|s| s.as_str()) == Some(expected.as_str());
                    if secret_ok {
                        let paths: Vec<PathBuf> = val
                            .get("paths")
                            .and_then(|a| a.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(PathBuf::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        // Acknowledge IPC immediately so Explorer never blocks while hotspot starts
                        let _ = write_half.write_all(b"OK\n").await;
                        let _ = write_half.flush().await;
                        tokio::spawn(st.dispatch_outgoing_files(paths));
                        return;
                    }
                }
            }
            let _ = write_half.write_all(b"ERR\n").await;
            let _ = write_half.flush().await;
        });
    }
}

fn main() {
    let cfg = AppConfig::load_or_create();
    let initial_send_paths = extract_cli_send_paths();
    if !initial_send_paths.is_empty() && try_forward_via_ipc(&cfg, &initial_send_paths) {
        return;
    }

    // Enforce single instance via named Win32 mutex
    let mutex_name = to_wide("Local\\QuickDrop_SingleInstance_Mutex");
    let _mutex_handle = unsafe {
        let h = CreateMutexW(null(), 1, mutex_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        h
    };

    // Register Windows Explorer context menu ("Отправить через QuickDrop")
    register_explorer_context_menu();

    let first_run_unpaired = cfg.trusted_devices.is_empty();
    let initial_pin = generate_pin();
    let auto_clip = cfg.auto_clipboard;
    let pc_name = cfg.device_name.clone();
    let device_id = cfg.device_id.clone();

    let clipboard_guard = Arc::new(ClipboardGuard::new(auto_clip));
    let (ws_tx, _) = broadcast::channel::<String>(64);

    let state = Arc::new(SharedState {
        config: Mutex::new(cfg),
        active_pin: Mutex::new(initial_pin.clone()),
        status: Mutex::new(ConnectionStatus::Searching),
        clipboard_guard: clipboard_guard.clone(),
        ws_tx: ws_tx.clone(),
        outgoing_files: Mutex::new(HashMap::new()),
        pending_turbo_offers: Mutex::new(Vec::new()),
        turbo_notify: tokio::sync::Notify::new(),
        on_status_change: Mutex::new(None),
    });

    // Start ultra-lightweight Tokio runtime (2 worker threads -> minimal RAM)
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Tokio runtime");

    // Start Win32 clipboard listener thread
    let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<ClipboardPayload>();
    start_clipboard_listener(clipboard_guard.clone(), clip_tx);

    // Forward local clipboard changes to connected phone over WebSocket
    let ws_tx_clip = ws_tx.clone();
    rt.spawn(async move {
        while let Some(payload) = clip_rx.recv().await {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let evt = match payload {
                ClipboardPayload::Text { text, hash } => WsEvent::ClipboardText {
                    text,
                    hash,
                    ts: now_ms,
                },
                ClipboardPayload::Image { png_bytes, hash } => {
                    if png_bytes.len() > 10 * 1024 * 1024 {
                        continue;
                    }
                    WsEvent::ClipboardImage {
                        mime: "image/png".to_string(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(&png_bytes),
                        hash,
                        ts: now_ms,
                    }
                }
            };
            if let Ok(json) = serde_json::to_string(&evt) {
                let _ = ws_tx_clip.send(json);
            }
        }
    });

    // Publish mDNS (_quickdrop._tcp.local.) & start UDP discovery responder
    let net_info = collect_network_info();
    let _mdns_guard = start_mdns_advertiser(&device_id, &pc_name, &net_info);
    rt.spawn(run_udp_discovery_responder(
        device_id.clone(),
        pc_name.clone(),
    ));

    // Start Single-Instance local IPC server on 127.0.0.1:53319
    rt.spawn(run_local_ipc_server(state.clone()));

    // If launched via Explorer "Отправить через QuickDrop" while daemon wasn't running yet,
    // queue those files so they send automatically as soon as the phone connects.
    if !initial_send_paths.is_empty() {
        let paths: Vec<PathBuf> = initial_send_paths.into_iter().map(PathBuf::from).collect();
        rt.spawn(state.clone().dispatch_outgoing_files(paths));
    }

    // Start Axum HTTP + WebSocket server on 0.0.0.0:53317 with 4 MB TCP buffers + TCP_NODELAY
    let server_state = state.clone();
    rt.spawn(async move {
        let app = build_router(server_state);
        let addr = SocketAddr::from(([0, 0, 0, 0], HTTP_PORT));
        let listener = (|| -> std::io::Result<tokio::net::TcpListener> {
            let sock = socket2::Socket::new(
                socket2::Domain::IPV4,
                socket2::Type::STREAM,
                Some(socket2::Protocol::TCP),
            )?;
            let _ = sock.set_reuse_address(true);
            let _ = sock.set_nodelay(true);
            let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
            let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
            sock.set_nonblocking(true)?;
            sock.bind(&addr.into())?;
            sock.listen(128)?;
            let std_listener: std::net::TcpListener = sock.into();
            tokio::net::TcpListener::from_std(std_listener)
        })();
        if let Ok(listener) = listener {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        }
    });

    // Build native Windows system tray menu
    let tray_menu = Menu::new();
    let item_status = MenuItem::new(ConnectionStatus::Searching.label(), false, None);
    let item_open_folder = MenuItem::new("Открыть папку QuickDrop", true, None);
    let item_send_file = MenuItem::new("Отправить файл...", true, None);
    let item_auto_clip = CheckMenuItem::new("Авто-буфер", true, auto_clip, None);
    let item_autostart =
        CheckMenuItem::new("Запускать с Windows", true, is_autostart_enabled(), None);
    let item_settings = MenuItem::new("Настройки...", true, None);
    let item_show_pin = MenuItem::new("Показать PIN для привязки", true, None);
    let item_check_update = MenuItem::new(
        format!("Проверить обновления (v{})", updater::CURRENT_VERSION),
        true,
        None,
    );
    let item_exit = MenuItem::new("Выход", true, None);

    let _ = tray_menu.append(&item_status);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_open_folder);
    let _ = tray_menu.append(&item_send_file);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_auto_clip);
    let _ = tray_menu.append(&item_autostart);
    let _ = tray_menu.append(&item_settings);
    let _ = tray_menu.append(&item_show_pin);
    let _ = tray_menu.append(&item_check_update);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_exit);

    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("QuickDrop — Поиск телефона...")
        .with_icon(load_tray_icon())
        .build()
        .expect("Failed to create tray icon");

    let main_thread_id = unsafe { GetCurrentThreadId() };
    const WM_STATUS_UPDATE: u32 = WM_APP + 1;
    const WM_MENU_EVENT: u32 = WM_APP + 2;

    // Channel for thread-safe status updates routed back to the Win32 UI thread
    let (status_tx, status_rx) = std::sync::mpsc::channel::<ConnectionStatus>();
    if let Ok(mut cb) = state.on_status_change.lock() {
        *cb = Some(Box::new(move |new_status| {
            let _ = status_tx.send(new_status);
            unsafe {
                PostThreadMessageW(main_thread_id, WM_STATUS_UPDATE, 0, 0);
            }
        }));
    }

    // Wake up the main Win32 message loop whenever a tray menu item is clicked (0% idle CPU)
    let (menu_tx, menu_rx) = std::sync::mpsc::channel::<MenuEvent>();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let _ = menu_tx.send(event);
        unsafe {
            PostThreadMessageW(main_thread_id, WM_MENU_EVENT, 0, 0);
        }
    }));

    // Show pairing PIN on first launch when no phone is paired yet
    if first_run_unpaired {
        show_pin_dialog(&initial_pin, &pc_name);
    }

    let id_open = item_open_folder.id().clone();
    let id_send = item_send_file.id().clone();
    let id_clip = item_auto_clip.id().clone();
    let id_auto = item_autostart.id().clone();
    let id_settings = item_settings.id().clone();
    let id_pin = item_show_pin.id().clone();
    let id_update = item_check_update.id().clone();
    let id_exit = item_exit.id().clone();

    let register_configured_hotkey = |st: &SharedState| unsafe {
        UnregisterHotKey(null_mut(), HOTKEY_SEND_ID);
        let (mods, vk) = {
            let cfg = st.config.lock().unwrap();
            (cfg.hotkey_modifiers, cfg.hotkey_vk)
        };
        if vk != 0 && mods != 0 {
            RegisterHotKey(null_mut(), HOTKEY_SEND_ID, mods | MOD_NOREPEAT, vk);
        }
    };
    register_configured_hotkey(&state);

    // Native Win32 message loop for tray icon + global hotkey (blocks with 0% CPU until event)
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == WM_HOTKEY && msg.wParam == HOTKEY_SEND_ID as usize {
                let st_hk = state.clone();
                let handle = rt.handle().clone();
                std::thread::spawn(move || {
                    let paths = hotspot::get_selected_explorer_paths();
                    if !paths.is_empty() {
                        handle.spawn(st_hk.dispatch_outgoing_files(paths));
                    }
                });
                continue;
            }
            if msg.message == settings_ui::WM_HOTKEY_RELOAD {
                register_configured_hotkey(&state);
                continue;
            }
            if msg.message == WM_STATUS_UPDATE {
                while let Ok(new_status) = status_rx.try_recv() {
                    let label = new_status.label();
                    item_status.set_text(&label);
                    let _ = tray_icon.set_tooltip(Some(format!("QuickDrop — {}", label)));
                }
                continue;
            }
            if msg.message == WM_MENU_EVENT {
                while let Ok(event) = menu_rx.try_recv() {
                    if event.id == id_open {
                        open_folder_in_explorer(&AppConfig::downloads_dir());
                    } else if event.id == id_send {
                        let state_send = state.clone();
                        let handle = rt.handle().clone();
                        std::thread::spawn(move || {
                            let files: Vec<PathBuf> = pick_files_dialog();
                            if !files.is_empty() {
                                handle.spawn(state_send.dispatch_outgoing_files(files));
                            }
                        });
                    } else if event.id == id_clip {
                        let checked = item_auto_clip.is_checked();
                        state.clipboard_guard.set_enabled(checked);
                        if let Ok(mut c) = state.config.lock() {
                            c.auto_clipboard = checked;
                            c.save();
                        }
                    } else if event.id == id_auto {
                        let checked = item_autostart.is_checked();
                        set_autostart(checked);
                    } else if event.id == id_settings {
                        settings_ui::open_settings_window(state.clone(), main_thread_id);
                    } else if event.id == id_pin {
                        let pin = state.rotate_pin();
                        let name = state.config.lock().unwrap().device_name.clone();
                        show_pin_dialog(&pin, &name);
                    } else if event.id == id_update {
                        rt.spawn(async move {
                            updater::check_and_apply_update().await;
                        });
                    } else if event.id == id_exit {
                        hotspot::stop_turbo_hotspot("application exit");
                        PostQuitMessage(0);
                        std::process::exit(0);
                    }
                }
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
