use crate::win_integration::to_wide;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::ptr::{copy_nonoverlapping, null, null_mut};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
    TranslateMessage, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE, WNDCLASSW,
};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;

#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Text { text: String, hash: String },
    Image { png_bytes: Vec<u8>, hash: String },
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub struct ClipboardGuard {
    pub last_remote_hash: Mutex<Option<String>>,
    pub last_local_hash: Mutex<Option<String>>,
    pub enabled: Mutex<bool>,
}

impl ClipboardGuard {
    pub fn new(enabled: bool) -> Self {
        Self {
            last_remote_hash: Mutex::new(None),
            last_local_hash: Mutex::new(None),
            enabled: Mutex::new(enabled),
        }
    }

    pub fn set_enabled(&self, val: bool) {
        if let Ok(mut g) = self.enabled.lock() {
            *g = val;
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.lock().map(|g| *g).unwrap_or(true)
    }

    pub fn mark_remote_hash(&self, hash: String) {
        if let Ok(mut g) = self.last_remote_hash.lock() {
            *g = Some(hash);
        }
    }
}

static CLIPBOARD_TX: Mutex<Option<mpsc::UnboundedSender<ClipboardPayload>>> = Mutex::new(None);
static CLIPBOARD_GUARD: Mutex<Option<Arc<ClipboardGuard>>> = Mutex::new(None);

unsafe extern "system" fn clip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        handle_local_clipboard_change();
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn handle_local_clipboard_change() {
    let guard = match CLIPBOARD_GUARD.lock().ok().and_then(|g| g.clone()) {
        Some(g) => g,
        None => return,
    };
    if !guard.is_enabled() {
        return;
    }

    let payload = match read_windows_clipboard() {
        Some(p) => p,
        None => return,
    };

    let hash = match &payload {
        ClipboardPayload::Text { hash, .. } => hash.clone(),
        ClipboardPayload::Image { hash, .. } => hash.clone(),
    };

    // Loop protection: skip if this exact hash came from the remote phone
    if let Ok(remote) = guard.last_remote_hash.lock() {
        if remote.as_deref() == Some(hash.as_str()) {
            return;
        }
    }
    // Deduplicate identical consecutive local copies
    if let Ok(mut local) = guard.last_local_hash.lock() {
        if local.as_deref() == Some(hash.as_str()) {
            return;
        }
        *local = Some(hash);
    }

    if let Ok(tx_guard) = CLIPBOARD_TX.lock() {
        if let Some(ref tx) = *tx_guard {
            let _ = tx.send(payload);
        }
    }
}

/// Spawns a dedicated ultra-lightweight Win32 thread listening to `WM_CLIPBOARDUPDATE` (0% idle CPU).
pub fn start_clipboard_listener(
    guard: Arc<ClipboardGuard>,
    tx: mpsc::UnboundedSender<ClipboardPayload>,
) {
    if let Ok(mut g) = CLIPBOARD_GUARD.lock() {
        *g = Some(guard);
    }
    if let Ok(mut t) = CLIPBOARD_TX.lock() {
        *t = Some(tx);
    }

    std::thread::spawn(move || unsafe {
        let hinstance = GetModuleHandleW(null());
        let class_name = to_wide("QuickDropClipboardWnd");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(clip_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            return;
        }

        AddClipboardFormatListener(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        RemoveClipboardFormatListener(hwnd);
    });
}

fn read_windows_clipboard() -> Option<ClipboardPayload> {
    unsafe {
        // Retry briefly because another app may still hold the clipboard open
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return None;
        }

        let cf_png = RegisterClipboardFormatW(to_wide("PNG").as_ptr());

        let result = if cf_png != 0 && IsClipboardFormatAvailable(cf_png) != 0 {
            read_clipboard_png_locked(cf_png)
        } else if IsClipboardFormatAvailable(CF_DIB) != 0 {
            read_clipboard_dib_locked(CF_DIB)
        } else if IsClipboardFormatAvailable(CF_DIBV5) != 0 {
            read_clipboard_dib_locked(CF_DIBV5)
        } else if IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
            read_clipboard_text_locked()
        } else {
            None
        };

        CloseClipboard();
        result
    }
}

unsafe fn read_clipboard_text_locked() -> Option<ClipboardPayload> {
    let handle = GetClipboardData(CF_UNICODETEXT);
    if handle.is_null() {
        return None;
    }
    let ptr = GlobalLock(handle as HGLOBAL) as *const u16;
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
        if len > 1_000_000 {
            break;
        }
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    let text = String::from_utf16_lossy(slice);
    GlobalUnlock(handle as HGLOBAL);

    if text.is_empty() {
        return None;
    }
    let hash = sha256_hex(text.as_bytes());
    Some(ClipboardPayload::Text { text, hash })
}

unsafe fn read_clipboard_png_locked(cf_png: u32) -> Option<ClipboardPayload> {
    let handle = GetClipboardData(cf_png);
    if handle.is_null() {
        return None;
    }
    let size = GlobalSize(handle as HGLOBAL);
    if size == 0 || size > 12 * 1024 * 1024 {
        return None;
    }
    let ptr = GlobalLock(handle as HGLOBAL) as *const u8;
    if ptr.is_null() {
        return None;
    }
    let png_bytes = std::slice::from_raw_parts(ptr, size).to_vec();
    GlobalUnlock(handle as HGLOBAL);

    if png_bytes.len() < 8 || &png_bytes[0..4] != b"\x89PNG" {
        return None;
    }
    let hash = sha256_hex(&png_bytes);
    Some(ClipboardPayload::Image { png_bytes, hash })
}

unsafe fn read_clipboard_dib_locked(format: u32) -> Option<ClipboardPayload> {
    let handle = GetClipboardData(format);
    if handle.is_null() {
        return None;
    }
    let ptr = GlobalLock(handle as HGLOBAL) as *const u8;
    if ptr.is_null() {
        return None;
    }

    let hdr = &*(ptr as *const BITMAPINFOHEADER);
    let width = hdr.biWidth;
    let height = hdr.biHeight;
    let bpp = hdr.biBitCount;
    let compression = hdr.biCompression;
    let header_size = hdr.biSize as usize;

    if width <= 0 || height == 0 || (bpp != 24 && bpp != 32) {
        GlobalUnlock(handle as HGLOBAL);
        return None;
    }

    let w = width as usize;
    let h = height.unsigned_abs() as usize;
    if w > 8192 || h > 8192 {
        GlobalUnlock(handle as HGLOBAL);
        return None;
    }

    // BI_BITFIELDS (3) adds 12 bytes of masks after BITMAPINFOHEADER (when biSize == 40)
    let masks_offset = if compression == 3 && header_size == 40 {
        12
    } else {
        0
    };
    let pixels_ptr = ptr.add(header_size + masks_offset);
    let bytes_per_pixel = (bpp / 8) as usize;
    let row_stride = ((w * bytes_per_pixel + 3) / 4) * 4;
    let bottom_up = height > 0;

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_y = if bottom_up { h - 1 - y } else { y };
        let row = pixels_ptr.add(src_y * row_stride);
        for x in 0..w {
            let b = *row.add(x * bytes_per_pixel);
            let g = *row.add(x * bytes_per_pixel + 1);
            let r = *row.add(x * bytes_per_pixel + 2);
            let a = if bytes_per_pixel == 4 {
                let raw_a = *row.add(x * bytes_per_pixel + 3);
                if raw_a == 0 { 255 } else { raw_a }
            } else {
                255
            };
            let dst = (y * w + x) * 4;
            rgba[dst] = r;
            rgba[dst + 1] = g;
            rgba[dst + 2] = b;
            rgba[dst + 3] = a;
        }
    }

    GlobalUnlock(handle as HGLOBAL);

    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut png_bytes), w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }

    let hash = sha256_hex(&png_bytes);
    Some(ClipboardPayload::Image { png_bytes, hash })
}

pub fn write_windows_clipboard_text(text: &str, guard: &ClipboardGuard) {
    let hash = sha256_hex(text.as_bytes());
    guard.mark_remote_hash(hash);

    let wide = to_wide(text);
    let byte_len = wide.len() * 2;

    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if !hmem.is_null() {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                GlobalUnlock(hmem);
                SetClipboardData(CF_UNICODETEXT, hmem as _);
            }
        }
        CloseClipboard();
    }
}

pub fn write_windows_clipboard_png(png_bytes: &[u8], guard: &ClipboardGuard) {
    let hash = sha256_hex(png_bytes);
    guard.mark_remote_hash(hash);

    let decoder = png::Decoder::new(Cursor::new(png_bytes));
    let Ok(mut reader) = decoder.read_info() else {
        return;
    };
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let Ok(info) = reader.next_frame(&mut buf) else {
        return;
    };

    let w = info.width as usize;
    let h = info.height as usize;
    let src = &buf[..info.buffer_size()];

    // Convert decoded PNG into bottom-up 32-bit BGRA CF_DIB
    let hdr_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let pixel_bytes = w * h * 4;
    let total_size = hdr_size + pixel_bytes;

    let mut dib = vec![0u8; total_size];
    let hdr = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: w as i32,
        biHeight: h as i32, // bottom-up
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: pixel_bytes as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };

    unsafe {
        copy_nonoverlapping(&hdr as *const _ as *const u8, dib.as_mut_ptr(), hdr_size);
    }

    let pixels = &mut dib[hdr_size..];
    for y in 0..h {
        let dst_y = h - 1 - y;
        for x in 0..w {
            let (r, g, b, a) = match info.color_type {
                png::ColorType::Rgba => {
                    let i = (y * w + x) * 4;
                    (src[i], src[i + 1], src[i + 2], src[i + 3])
                }
                png::ColorType::Rgb => {
                    let i = (y * w + x) * 3;
                    (src[i], src[i + 1], src[i + 2], 255)
                }
                png::ColorType::GrayscaleAlpha => {
                    let i = (y * w + x) * 2;
                    (src[i], src[i], src[i], src[i + 1])
                }
                png::ColorType::Grayscale => {
                    let v = src[y * w + x];
                    (v, v, v, 255)
                }
                _ => (0, 0, 0, 255),
            };
            let dst = (dst_y * w + x) * 4;
            pixels[dst] = b;
            pixels[dst + 1] = g;
            pixels[dst + 2] = r;
            pixels[dst + 3] = a;
        }
    }

    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_size);
        if !hmem.is_null() {
            let dst = GlobalLock(hmem) as *mut u8;
            if !dst.is_null() {
                copy_nonoverlapping(dib.as_ptr(), dst, total_size);
                GlobalUnlock(hmem);
                SetClipboardData(CF_DIB, hmem as _);
            }
        }
        CloseClipboard();
    }
}
