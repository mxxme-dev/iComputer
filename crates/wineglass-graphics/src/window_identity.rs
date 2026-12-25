//! Windows desktop shell identity shared by the runtime and launcher.
use winit::{
    platform::windows::WindowBuilderExtWindows,
    window::{Icon, WindowBuilder},
};

pub const ID_ENV: &str = "WINEGLASS_GAME_APP_ID";
pub const ICON_ENV: &str = "WINEGLASS_GAME_ICON_RGBA";
#[allow(dead_code)] // Only used by the launcher executable.
pub const LAUNCHER_ID: &str = "Wineglass.Launcher";
pub const GAME_PREFIX: &str = "Wineglass.Game.";
pub const SIDE: usize = 48;

pub fn game_id(key: &str) -> String {
    // Stable across launches and not dependent on case, punctuation, or the Windows
    // AppUserModelID's length limits. The key is the bundle identifier when known.
    let mut hash = 0xcbf29ce484222325u64;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{GAME_PREFIX}{hash:016x}")
}

pub fn set_process_id(id: &str) {
    #[link(name = "shell32")]
    extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(id: *const u16) -> i32;
    }
    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    // Best effort: shell grouping must not stop a game from launching.
    unsafe {
        SetCurrentProcessExplicitAppUserModelID(wide.as_ptr());
    }
}

pub fn set_game_process_id(fallback: &str) {
    let id = std::env::var(ID_ENV)
        .ok()
        .filter(|id| {
            id.strip_prefix(GAME_PREFIX).is_some_and(|suffix| {
                suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            })
        })
        .unwrap_or_else(|| game_id(fallback));
    set_process_id(&id);
}

pub fn encode_icon(width: usize, height: usize, rgba: &[u8]) -> Option<String> {
    use std::fmt::Write;
    if width == 0
        || height == 0
        || width > 512
        || height > 512
        || rgba.len() != width.checked_mul(height)?.checked_mul(4)?
    {
        return None;
    }
    // 48*48*8 = 18432 UTF-16 characters, below the Win32 environment limit.
    let mut encoded = String::with_capacity(SIDE * SIDE * 8);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let at = ((y * height / SIDE) * width + x * width / SIDE) * 4;
            for byte in &rgba[at..at + 4] {
                write!(encoded, "{byte:02x}").ok()?;
            }
        }
    }
    Some(encoded)
}

/// Establish desktop identity before the runtime opens a game window. If the
/// launcher sent a valid icon, retain it rather than decoding the bundle twice.
#[allow(dead_code)] // Runtime only; launcher prepares the child environment.
pub fn configure_bundle_identity(id: &str, icon: Option<(usize, usize, &[u8])>) {
    let retain_supplied_icon = has_game_icon(id);
    std::env::set_var(ID_ENV, game_id(id));
    if let Some(encoded) = icon.and_then(|(w, h, rgba)| encode_icon(w, h, rgba)) {
        std::env::set_var(ICON_ENV, encoded);
    } else if !retain_supplied_icon {
        std::env::remove_var(ICON_ENV);
    }
}

/// A launcher-supplied icon is present and structurally usable.
#[allow(dead_code)]
pub fn has_game_icon(id: &str) -> bool {
    std::env::var(ID_ENV).as_deref() == Ok(game_id(id).as_str()) && game_icon().is_some()
}

pub fn game_icon() -> Option<Icon> {
    let hex = std::env::var(ICON_ENV).ok()?;
    if hex.len() != SIDE * SIDE * 8 {
        return None;
    }
    let rgba = hex
        .as_bytes()
        .chunks_exact(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    Icon::from_rgba(rgba, SIDE as u32, SIDE as u32).ok()
}

pub fn with_icon(builder: WindowBuilder, icon: Option<Icon>) -> WindowBuilder {
    builder
        .with_window_icon(icon.clone())
        .with_taskbar_icon(icon)
}
