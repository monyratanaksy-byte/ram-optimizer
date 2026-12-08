//! Speed settings for the check-up: reading them, and the one-click fixes
//! (see `crate::fixes`). Everything goes through Windows' own APIs and
//! registry settings, the same ones the Settings app changes.

use std::collections::HashSet;
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY,
    DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS,
};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerSetActiveScheme, SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::registry::{string_value, RegKey, Root};
use super::wide;
use crate::fixes::FixId;

// Power plans.
const PLAN_SAVER: GUID = GUID::from_u128(0xa1841308_3541_4fab_bc81_f71556f20b4a);
const PLAN_BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const PLAN_HIGH: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);
const PLAN_ULTIMATE: GUID = GUID::from_u128(0xe9a42b02_d5df_448d_aa00_03f14749eb61);
// Power modes (the slider in Settings > Power), layered on a balanced plan.
const MODE_EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const MODE_BALANCED: GUID = GUID::from_u128(0);
const MODE_BETTER: GUID = GUID::from_u128(0x3af9b8d9_7c97_431d_ad78_34a8bfea439f);
const MODE_BEST: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

// These two are undocumented, so they're missing from Microsoft's import
// library (powrprof.lib) and the MSVC linker can't find them. raw-dylib binds
// to powrprof.dll directly, which works with both MSVC and MinGW.
#[link(name = "powrprof", kind = "raw-dylib")]
extern "system" {
    // Behind the power mode slider; exported by powrprof.dll since Windows 10
    // 1709 but not declared in windows-sys.
    fn PowerGetEffectiveOverlayScheme(mode: *mut GUID) -> u32;
    fn PowerSetActiveOverlayScheme(mode: *const GUID) -> u32;
}

const GPU_PREFERENCES: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
/// What Settings > Display > Graphics writes for "High performance".
const HIGH_PERFORMANCE_GPU: &str = "GpuPreference=2;";
const GAME_DVR: &str = r"Software\Microsoft\Windows\CurrentVersion\GameDVR";
const GAME_BAR: &str = r"Software\Microsoft\GameBar";
const GRAPHICS_DRIVERS: &str = r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers";
/// Display adapters' driver settings, one numbered subkey per adapter.
const DISPLAY_CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
/// A previous value that didn't exist, so undo deletes it again.
const MISSING: &str = "missing";

/// Fact lines for `checkup::evaluate`.
pub fn facts() -> String {
    let mut lines = Vec::new();
    if let Some(mode) = power_mode() {
        lines.push(format!("power|{mode}"));
    }
    let mut power: SYSTEM_POWER_STATUS = unsafe { zeroed() };
    if unsafe { GetSystemPowerStatus(&mut power) } != 0 {
        // 128 = no battery at all (a desktop).
        let on_battery = power.ACLineStatus == 0 && power.BatteryFlag != 128;
        lines.push(format!("battery|{}", truth(on_battery)));
    }
    for display in displays() {
        lines.push(format!("display|{}|{}|{}", display.name, display.current, display.max));
    }
    for gpu in gpus() {
        lines.push(format!("gpu|{gpu}"));
    }
    let preferences = RegKey::open(Root::CurrentUser, GPU_PREFERENCES);
    for game in known_games() {
        let on_gpu = preferences
            .as_ref()
            .and_then(|key| key.get(&game))
            .is_some_and(|data| string_value(&data).contains("GpuPreference=2"));
        lines.push(format!("game|{game}|{}", truth(on_gpu)));
    }
    let recording = RegKey::open(Root::CurrentUser, GAME_DVR).and_then(|key| key.get_dword("HistoricalCaptureEnabled"));
    lines.push(format!("recording|{}", truth(recording == Some(1))));
    // Game Mode is on unless it was turned off.
    let game_mode = RegKey::open(Root::CurrentUser, GAME_BAR).and_then(|key| key.get_dword("AutoGameModeEnabled"));
    lines.push(format!("gamemode|{}", truth(game_mode != Some(0))));
    // 2 = on, 1 = off; missing means the graphics card doesn't support it.
    match RegKey::open(Root::LocalMachine, GRAPHICS_DRIVERS).and_then(|key| key.get_dword("HwSchMode")) {
        Some(2) => lines.push("hags|True".into()),
        Some(1) => lines.push("hags|False".into()),
        _ => {}
    }
    if let Some((drive, free, total)) = system_drive_space() {
        lines.push(format!("disk|{drive}|{free}|{total}"));
    }
    lines.join("\n") + "\n"
}

/// Applies a fix; returns the setting it replaced, for undo.
pub fn apply(id: FixId) -> Result<String, String> {
    match id {
        FixId::PowerMode => {
            let plan = active_plan().ok_or("Couldn't read the power plan")?;
            let mode = overlay().unwrap_or(MODE_BALANCED);
            // The modes only exist on top of a balanced plan.
            if same(&plan, &PLAN_SAVER) && unsafe { PowerSetActiveScheme(null_mut(), &PLAN_BALANCED) } != 0 {
                return Err("Windows didn't allow changing the power plan".into());
            }
            if unsafe { PowerSetActiveOverlayScheme(&MODE_BEST) } != 0 {
                return Err("Windows didn't allow changing the power mode".into());
            }
            Ok(format!("{},{}", guid_text(&plan), guid_text(&mode)))
        }
        FixId::RefreshRate => {
            let mut previous = Vec::new();
            for display in displays().into_iter().filter(|d| d.current < d.max) {
                if set_refresh_rate(&display.name, display.max) {
                    previous.push(format!("{}={}", display.name, display.current));
                }
            }
            if previous.is_empty() {
                return Err("Windows didn't allow changing the refresh rate".into());
            }
            Ok(previous.join(";"))
        }
        FixId::GamesOnGpu => {
            let key = RegKey::create(Root::CurrentUser, GPU_PREFERENCES)?;
            let mut previous = Vec::new();
            for game in known_games() {
                let old = key.get(&game).map(|data| string_value(&data));
                if old.as_deref().is_some_and(|value| value.contains("GpuPreference=2")) {
                    continue;
                }
                key.set_string(&game, HIGH_PERFORMANCE_GPU)?;
                previous.push(format!("{game}\t{}", old.unwrap_or_default()));
            }
            Ok(previous.join("|"))
        }
        FixId::BackgroundRecording => set_dword(Root::CurrentUser, GAME_DVR, "HistoricalCaptureEnabled", 0),
        FixId::GameMode => set_dword(Root::CurrentUser, GAME_BAR, "AutoGameModeEnabled", 1),
        FixId::GpuScheduling => set_dword(Root::LocalMachine, GRAPHICS_DRIVERS, "HwSchMode", 2)
            .map_err(|_| "Turn on Admin mode in Settings first".to_string()),
    }
}

/// Puts back what `apply` returned.
pub fn undo(id: FixId, previous: &str) -> Result<(), String> {
    match id {
        FixId::PowerMode => {
            let (plan, mode) = previous.split_once(',').ok_or("Nothing to undo")?;
            if let Some(plan) = parse_guid(plan) {
                unsafe { PowerSetActiveScheme(null_mut(), &plan) };
            }
            if let Some(mode) = parse_guid(mode) {
                unsafe { PowerSetActiveOverlayScheme(&mode) };
            }
            Ok(())
        }
        FixId::RefreshRate => {
            for entry in previous.split(';') {
                if let Some((name, hz)) = entry.split_once('=') {
                    set_refresh_rate(name, hz.parse().unwrap_or(60));
                }
            }
            Ok(())
        }
        FixId::GamesOnGpu => {
            let key = RegKey::create(Root::CurrentUser, GPU_PREFERENCES)?;
            for entry in previous.split('|') {
                let Some((game, old)) = entry.split_once('\t') else { continue };
                if old.is_empty() {
                    key.delete(game);
                } else {
                    key.set_string(game, old)?;
                }
            }
            Ok(())
        }
        FixId::BackgroundRecording => restore_dword(Root::CurrentUser, GAME_DVR, "HistoricalCaptureEnabled", previous),
        FixId::GameMode => restore_dword(Root::CurrentUser, GAME_BAR, "AutoGameModeEnabled", previous),
        FixId::GpuScheduling => restore_dword(Root::LocalMachine, GRAPHICS_DRIVERS, "HwSchMode", previous)
            .map_err(|_| "Turn on Admin mode in Settings first".to_string()),
    }
}

/// Opens a Windows Settings page.
pub fn open(uri: &str) -> Result<(), String> {
    let (verb, target) = (wide("open"), wide(uri));
    let result = unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    if result as isize <= 32 {
        return Err("Couldn't open Settings".into());
    }
    Ok(())
}

fn truth(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// Sets a DWORD; returns the old value (or `MISSING`) for undo.
fn set_dword(root: Root, path: &str, name: &str, value: u32) -> Result<String, String> {
    let key = RegKey::create(root, path)?;
    let previous = key.get_dword(name).map_or(MISSING.to_string(), |old| old.to_string());
    key.set_dword(name, value)?;
    Ok(previous)
}

fn restore_dword(root: Root, path: &str, name: &str, previous: &str) -> Result<(), String> {
    let key = RegKey::create(root, path)?;
    match previous.parse() {
        Ok(value) => key.set_dword(name, value),
        Err(_) => {
            key.delete(name);
            Ok(())
        }
    }
}

/* Power ---------------------------------------------------------------------- */

fn active_plan() -> Option<GUID> {
    let mut plan: *mut GUID = null_mut();
    if unsafe { PowerGetActiveScheme(null_mut(), &mut plan) } != 0 || plan.is_null() {
        return None;
    }
    let guid = unsafe { *plan };
    unsafe { LocalFree(plan.cast()) };
    Some(guid)
}

fn overlay() -> Option<GUID> {
    let mut mode = GUID::from_u128(0);
    (unsafe { PowerGetEffectiveOverlayScheme(&mut mode) } == 0).then_some(mode)
}

/// "saver", "high", or the power mode on a balanced plan.
fn power_mode() -> Option<&'static str> {
    let plan = active_plan()?;
    if same(&plan, &PLAN_SAVER) {
        return Some("saver");
    }
    if same(&plan, &PLAN_HIGH) || same(&plan, &PLAN_ULTIMATE) {
        return Some("high");
    }
    let mode = overlay()?;
    [
        (MODE_EFFICIENCY, "efficiency"),
        (MODE_BALANCED, "balanced"),
        (MODE_BETTER, "better"),
        (MODE_BEST, "best"),
    ]
    .into_iter()
    .find(|(guid, _)| same(guid, &mode))
    .map(|(_, name)| name)
}

fn same(a: &GUID, b: &GUID) -> bool {
    guid_u128(a) == guid_u128(b)
}

fn guid_u128(guid: &GUID) -> u128 {
    (u128::from(guid.data1) << 96)
        | (u128::from(guid.data2) << 80)
        | (u128::from(guid.data3) << 64)
        | u128::from(u64::from_be_bytes(guid.data4))
}

fn guid_text(guid: &GUID) -> String {
    format!("{:032x}", guid_u128(guid))
}

fn parse_guid(text: &str) -> Option<GUID> {
    u128::from_str_radix(text.trim(), 16).ok().map(GUID::from_u128)
}

/* Displays and graphics ------------------------------------------------------ */

struct Display {
    /// e.g. `\\.\DISPLAY1`.
    name: String,
    current: u32,
    /// Highest refresh rate at the current resolution.
    max: u32,
}

fn displays() -> Vec<Display> {
    let mut found = Vec::new();
    for index in 0.. {
        let mut device: DISPLAY_DEVICEW = unsafe { zeroed() };
        device.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if unsafe { EnumDisplayDevicesW(null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let name_wide: Vec<u16> = device.DeviceName.iter().copied().take_while(|&c| c != 0).chain(Some(0)).collect();
        let Some(current) = display_mode(&name_wide, ENUM_CURRENT_SETTINGS) else { continue };
        let mut max = current.dmDisplayFrequency;
        for mode in 0.. {
            let Some(candidate) = display_mode(&name_wide, mode) else { break };
            if candidate.dmPelsWidth == current.dmPelsWidth
                && candidate.dmPelsHeight == current.dmPelsHeight
                && candidate.dmBitsPerPel == current.dmBitsPerPel
            {
                max = max.max(candidate.dmDisplayFrequency);
            }
        }
        found.push(Display {
            name: String::from_utf16_lossy(&name_wide[..name_wide.len() - 1]),
            // 0 or 1 means "hardware default".
            current: current.dmDisplayFrequency.max(1),
            max,
        });
    }
    found
}

fn display_mode(name: &[u16], mode: u32) -> Option<DEVMODEW> {
    let mut settings: DEVMODEW = unsafe { zeroed() };
    settings.dmSize = size_of::<DEVMODEW>() as u16;
    (unsafe { EnumDisplaySettingsW(name.as_ptr(), mode, &mut settings) } != 0).then_some(settings)
}

fn set_refresh_rate(name: &str, hz: u32) -> bool {
    let name = wide(name);
    let Some(mut settings) = display_mode(&name, ENUM_CURRENT_SETTINGS) else {
        return false;
    };
    settings.dmDisplayFrequency = hz;
    settings.dmFields = DM_DISPLAYFREQUENCY;
    let result = unsafe { ChangeDisplaySettingsExW(name.as_ptr(), &settings, null_mut(), CDS_UPDATEREGISTRY, null()) };
    result == DISP_CHANGE_SUCCESSFUL
}

/// Names of the real graphics chips (not remote or virtual ones).
fn gpus() -> Vec<String> {
    const NOT_HARDWARE: &[&str] = &["Microsoft", "Remote", "Virtual", "Parsec", "Meta", "Hyper-V", "Citrix"];
    let mut names: Vec<String> = (0..16)
        .filter_map(|i| RegKey::open(Root::LocalMachine, &format!(r"{DISPLAY_CLASS}\{i:04}")))
        .filter_map(|key| key.get("DriverDesc").map(|data| string_value(&data)))
        .filter(|name| !name.is_empty() && !NOT_HARDWARE.iter().any(|skip| name.contains(skip)))
        .collect();
    names.dedup();
    names
}

/* Games ---------------------------------------------------------------------- */

/// Games the app has seen running, one path per line.
fn games_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("RAM Optimizer").join("games.txt"))
}

fn known_games() -> Vec<String> {
    let text = games_file().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
    let mut seen = HashSet::new();
    text.lines()
        .map(str::trim)
        .filter(|path| !path.is_empty() && Path::new(path).exists())
        .filter(|path| seen.insert(path.to_lowercase()))
        .map(str::to_string)
        .collect()
}

/// Adds a game to the list the check-up offers to move to the gaming
/// graphics card.
pub(super) fn remember_game(path: &str) {
    let Some(file) = games_file() else { return };
    let known = std::fs::read_to_string(&file).unwrap_or_default();
    if known.lines().any(|line| line.trim().eq_ignore_ascii_case(path)) {
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{known}{path}\n"));
}

/* Disk ----------------------------------------------------------------------- */

fn system_drive_space() -> Option<(String, u64, u64)> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let root = wide(&format!("{drive}\\"));
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    (unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, &mut total_free) } != 0)
        .then_some((drive, free, total))
}
