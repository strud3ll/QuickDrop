use crate::server::SharedState;
use crate::win_integration::to_wide;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, GetStockObject, HBRUSH, HFONT, WHITE_BRUSH,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_CONTROL, VK_ESCAPE,
    VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    PostQuitMessage, PostThreadMessageW, RegisterClassW, SendMessageW, SetWindowTextW, ShowWindow,
    TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_GROUPBOX, BS_PUSHBUTTON,
    CW_USEDEFAULT, MSG, SW_SHOW, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_KEYDOWN, WM_SETFONT,
    WM_SYSKEYDOWN, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_SYSMENU, WS_VISIBLE,
};

pub const WM_HOTKEY_RELOAD: u32 = WM_APP + 3;

const ID_BTN_CHANGE: usize = 201;
const ID_BTN_RESET: usize = 202;
const ID_CHK_HOTSPOT: usize = 203;
const ID_BTN_CLOSE: usize = 204;

pub fn format_hotkey(mods: u32, vk: u32) -> String {
    if vk == 0 {
        return "Не задано".to_string();
    }
    let mut parts = Vec::new();
    if mods & MOD_CONTROL != 0 {
        parts.push("Ctrl".to_string());
    }
    if mods & MOD_ALT != 0 {
        parts.push("Alt".to_string());
    }
    if mods & MOD_SHIFT != 0 {
        parts.push("Shift".to_string());
    }
    if mods & MOD_WIN != 0 {
        parts.push("Win".to_string());
    }
    let key_name = match vk {
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0x20 => "Space".to_string(),
        0x0D => "Enter".to_string(),
        0x09 => "Tab".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        _ => format!("Key(0x{:02X})", vk),
    };
    parts.push(key_name);
    parts.join(" + ")
}

struct SettingsWindowContext {
    state: Arc<SharedState>,
    main_thread_id: u32,
    lbl_hotkey: HWND,
    btn_change: HWND,
    chk_hotspot: HWND,
    capturing: bool,
}

unsafe impl Send for SettingsWindowContext {}

static SETTINGS_CTX: Mutex<Option<SettingsWindowContext>> = Mutex::new(None);
static SETTINGS_OPEN: Mutex<bool> = Mutex::new(false);

unsafe fn set_text(hwnd: HWND, text: &str) {
    let w = to_wide(text);
    SetWindowTextW(hwnd, w.as_ptr());
}

unsafe fn current_modifiers() -> u32 {
    let mut mods = 0u32;
    if (GetKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0 {
        mods |= MOD_CONTROL;
    }
    if (GetKeyState(VK_MENU as i32) as u16 & 0x8000) != 0 {
        mods |= MOD_ALT;
    }
    if (GetKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0 {
        mods |= MOD_SHIFT;
    }
    if (GetKeyState(VK_LWIN as i32) as u16 & 0x8000) != 0
        || (GetKeyState(VK_RWIN as i32) as u16 & 0x8000) != 0
    {
        mods |= MOD_WIN;
    }
    mods
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk as u16,
        VK_CONTROL | VK_MENU | VK_SHIFT | VK_LWIN | VK_RWIN | 0xA0..=0xA5
    )
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            if let Ok(mut guard) = SETTINGS_CTX.lock() {
                if let Some(ref mut ctx) = *guard {
                    match id {
                        ID_BTN_CHANGE => {
                            ctx.capturing = true;
                            set_text(ctx.lbl_hotkey, "Нажмите сочетание клавиш...");
                            set_text(ctx.btn_change, "Ожидание...");
                            SetFocus(hwnd);
                        }
                        ID_BTN_RESET => {
                            ctx.capturing = false;
                            {
                                let mut cfg = ctx.state.config.lock().unwrap();
                                cfg.hotkey_modifiers = 0;
                                cfg.hotkey_vk = 0;
                                cfg.save();
                            }
                            set_text(ctx.lbl_hotkey, "Не задано");
                            set_text(ctx.btn_change, "Изменить");
                            PostThreadMessageW(ctx.main_thread_id, WM_HOTKEY_RELOAD, 0, 0);
                        }
                        ID_CHK_HOTSPOT => {
                            let checked = SendMessageW(ctx.chk_hotspot, BM_GETCHECK, 0, 0) == 1;
                            let mut cfg = ctx.state.config.lock().unwrap();
                            cfg.auto_hotspot = checked;
                            cfg.save();
                        }
                        ID_BTN_CLOSE => {
                            DestroyWindow(hwnd);
                        }
                        _ => {}
                    }
                }
            }
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam as u32;
            if let Ok(mut guard) = SETTINGS_CTX.lock() {
                if let Some(ref mut ctx) = *guard {
                    if ctx.capturing {
                        if vk == VK_ESCAPE as u32 {
                            ctx.capturing = false;
                            let (m, k) = {
                                let cfg = ctx.state.config.lock().unwrap();
                                (cfg.hotkey_modifiers, cfg.hotkey_vk)
                            };
                            set_text(ctx.lbl_hotkey, &format_hotkey(m, k));
                            set_text(ctx.btn_change, "Изменить");
                            return 0;
                        }
                        if is_modifier_vk(vk) {
                            return 0;
                        }
                        let mods = current_modifiers();
                        if mods == 0 {
                            // Require at least one modifier (Ctrl/Alt/Shift/Win) for a global hotkey
                            set_text(ctx.lbl_hotkey, "Добавьте Ctrl / Alt / Shift + клавишу");
                            return 0;
                        }
                        ctx.capturing = false;
                        {
                            let mut cfg = ctx.state.config.lock().unwrap();
                            cfg.hotkey_modifiers = mods;
                            cfg.hotkey_vk = vk;
                            cfg.save();
                        }
                        set_text(ctx.lbl_hotkey, &format_hotkey(mods, vk));
                        set_text(ctx.btn_change, "Изменить");
                        PostThreadMessageW(ctx.main_thread_id, WM_HOTKEY_RELOAD, 0, 0);
                        return 0;
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            if let Ok(mut guard) = SETTINGS_CTX.lock() {
                *guard = None;
            }
            if let Ok(mut open) = SETTINGS_OPEN.lock() {
                *open = false;
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Opens the native Win32 QuickDrop Settings window on a dedicated UI thread (0 idle RAM when closed).
pub fn open_settings_window(state: Arc<SharedState>, main_thread_id: u32) {
    {
        let mut open = SETTINGS_OPEN.lock().unwrap();
        if *open {
            return;
        }
        *open = true;
    }

    std::thread::spawn(move || unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(null());
        let class_name = to_wide("QuickDropSettingsWindow");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(settings_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: GetStockObject(WHITE_BRUSH as i32) as HBRUSH,
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let title = to_wide("QuickDrop — Настройки");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            430,
            290,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            if let Ok(mut open) = SETTINGS_OPEN.lock() {
                *open = false;
            }
            return;
        }

        let font_name = to_wide("Segoe UI");
        let font: HFONT = CreateFontW(
            -15,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            font_name.as_ptr(),
        );

        let (mods, vk, auto_hotspot) = {
            let cfg = state.config.lock().unwrap();
            (cfg.hotkey_modifiers, cfg.hotkey_vk, cfg.auto_hotspot)
        };

        let cls_btn = to_wide("BUTTON");
        let cls_static = to_wide("STATIC");

        // Card 1: Горячая клавиша отправки
        let grp_hotkey = CreateWindowExW(
            0,
            cls_btn.as_ptr(),
            to_wide("Горячая клавиша отправки").as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_GROUPBOX as u32,
            16,
            14,
            382,
            106,
            hwnd,
            null_mut(),
            hinstance,
            null(),
        );

        let lbl_hotkey = CreateWindowExW(
            0,
            cls_static.as_ptr(),
            to_wide(&format_hotkey(mods, vk)).as_ptr(),
            WS_CHILD | WS_VISIBLE,
            32,
            44,
            340,
            24,
            hwnd,
            null_mut(),
            hinstance,
            null(),
        );

        let btn_change = CreateWindowExW(
            0,
            cls_btn.as_ptr(),
            to_wide("Изменить").as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
            32,
            76,
            130,
            30,
            hwnd,
            ID_BTN_CHANGE as _,
            hinstance,
            null(),
        );

        let btn_reset = CreateWindowExW(
            0,
            cls_btn.as_ptr(),
            to_wide("Сбросить").as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
            174,
            76,
            110,
            30,
            hwnd,
            ID_BTN_RESET as _,
            hinstance,
            null(),
        );

        // Card 2: Турбо-хотспот 5 ГГц
        let grp_hotspot = CreateWindowExW(
            0,
            cls_btn.as_ptr(),
            to_wide("Турбо-хотспот 5 ГГц").as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_GROUPBOX as u32,
            16,
            132,
            382,
            68,
            hwnd,
            null_mut(),
            hinstance,
            null(),
        );

        let chk_hotspot = CreateWindowExW(
            0,
            cls_btn.as_ptr(),
            to_wide("Авто-хотспот для файлов > 100 МБ").as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX as u32,
            32,
            160,
            345,
            26,
            hwnd,
            ID_CHK_HOTSPOT as _,
            hinstance,
            null(),
        );
        SendMessageW(chk_hotspot, BM_SETCHECK, if auto_hotspot { 1 } else { 0 }, 0);

        let btn_close = CreateWindowExW(
            0,
            cls_btn.as_ptr(),
            to_wide("Готово").as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
            298,
            212,
            100,
            30,
            hwnd,
            ID_BTN_CLOSE as _,
            hinstance,
            null(),
        );

        for ctrl in [
            grp_hotkey,
            lbl_hotkey,
            btn_change,
            btn_reset,
            grp_hotspot,
            chk_hotspot,
            btn_close,
        ] {
            SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
        }

        if let Ok(mut guard) = SETTINGS_CTX.lock() {
            *guard = Some(SettingsWindowContext {
                state,
                main_thread_id,
                lbl_hotkey,
                btn_change,
                chk_hotspot,
                capturing: false,
            });
        }

        ShowWindow(hwnd, SW_SHOW);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}
