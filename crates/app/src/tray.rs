//! Tray icon with a small menu, so the app keeps running when its window is
//! closed.

use std::cell::Cell;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const ICON_SIZE: u32 = 32;
const ICON_RGBA: &[u8] = include_bytes!("../assets/tray-32.rgba");

pub enum TrayAction {
    Show,
    Optimize,
    ToggleGameMode,
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    /// What the icon shows now (percent, highlighted), to redraw only on change.
    shown: Cell<Option<(Option<u8>, bool)>>,
    game_mode: CheckMenuItem,
    open: MenuItem,
    optimize: MenuItem,
    quit: MenuItem,
}

impl Tray {
    /// Must be called once the event loop is running (macOS requires it).
    pub fn new() -> Result<Self, String> {
        let open = MenuItem::new("Open RAM Optimizer", true, None);
        let optimize = MenuItem::new("Optimize now", true, None);
        let game_mode = CheckMenuItem::new("Game mode", true, false, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &open,
            &PredefinedMenuItem::separator(),
            &optimize,
            &game_mode,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|e| e.to_string())?;

        let image = Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE).map_err(|e| e.to_string())?;
        let icon = TrayIconBuilder::new()
            .with_icon(image)
            .with_tooltip("RAM Optimizer")
            .with_menu(Box::new(menu))
            // Left click opens the window; right click shows the menu.
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { icon, shown: Cell::new(None), game_mode, open, optimize, quit })
    }

    /// Clicks and menu choices since the last call.
    pub fn actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            let left_click = matches!(
                event,
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                    | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. }
            );
            if left_click {
                actions.push(TrayAction::Show);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = event.id();
            if id == self.open.id() {
                actions.push(TrayAction::Show);
            } else if id == self.optimize.id() {
                actions.push(TrayAction::Optimize);
            } else if id == self.game_mode.id() {
                actions.push(TrayAction::ToggleGameMode);
            } else if id == self.quit.id() {
                actions.push(TrayAction::Quit);
            }
        }
        actions
    }

    pub fn update(&self, tooltip: &str, game_mode: bool) {
        let _ = self.icon.set_tooltip(Some(tooltip));
        self.game_mode.set_checked(game_mode);
    }

    /// Shows the RAM use as a number on the icon (orange when `alert`), or
    /// the app icon with `None`.
    pub fn show_percent(&self, percent: Option<u8>, alert: bool) {
        let wanted = (percent.map(|p| p.min(99)), alert && percent.is_some());
        if self.shown.get() == Some(wanted) {
            return;
        }
        self.shown.set(Some(wanted));
        let rgba = match wanted {
            (Some(percent), alert) => badge(percent, alert),
            (None, _) => ICON_RGBA.to_vec(),
        };
        if let Ok(image) = Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE) {
            let _ = self.icon.set_icon(Some(image));
        }
    }
}

/// 3x5 pixel digits, one row per entry, high bit on the left.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];
/// Each digit pixel becomes this many icon pixels: 12x20 digits, which stay
/// sharp when Windows shrinks the icon to 16x16.
const SCALE: usize = 4;
const BADGE: [u8; 3] = [0x24, 0x26, 0x2B];
const ALERT: [u8; 3] = [0xD9, 0x8A, 0x2B];

/// A rounded square with the number in white.
fn badge(percent: u8, alert: bool) -> Vec<u8> {
    let size = ICON_SIZE as usize;
    let mut rgba = vec![0u8; size * size * 4];
    let fill = if alert { ALERT } else { BADGE };
    // Rounded corners, softened by distance to the edge.
    let (half, radius) = (size as f32 / 2.0, 7.0);
    for y in 0..size {
        for x in 0..size {
            let dx = ((x as f32 + 0.5 - half).abs() - (half - radius)).max(0.0);
            let dy = ((y as f32 + 0.5 - half).abs() - (half - radius)).max(0.0);
            let outside = (dx * dx + dy * dy).sqrt() - radius;
            let alpha = (0.5 - outside).clamp(0.0, 1.0);
            let i = (y * size + x) * 4;
            rgba[i..i + 3].copy_from_slice(&fill);
            rgba[i + 3] = (alpha * 255.0) as u8;
        }
    }

    let digits: Vec<usize> = if percent >= 10 {
        vec![usize::from(percent / 10), usize::from(percent % 10)]
    } else {
        vec![usize::from(percent)]
    };
    let (width, gap) = (3 * SCALE, 3);
    let total = digits.len() * width + (digits.len() - 1) * gap;
    let (left, top) = ((size - total) / 2, (size - 5 * SCALE) / 2);
    for (n, &digit) in digits.iter().enumerate() {
        for (row, bits) in DIGITS[digit].iter().enumerate() {
            for column in 0..3 {
                if bits & (0b100 >> column) == 0 {
                    continue;
                }
                for py in 0..SCALE {
                    for px in 0..SCALE {
                        let x = left + n * (width + gap) + column * SCALE + px;
                        let y = top + row * SCALE + py;
                        let i = (y * size + x) * 4;
                        rgba[i..i + 4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
                    }
                }
            }
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_pixels(rgba: &[u8]) -> usize {
        rgba.chunks(4).filter(|p| p == &[0xFF, 0xFF, 0xFF, 0xFF]).count()
    }

    #[test]
    fn draws_one_or_two_digits() {
        let one = badge(7, false);
        let two = badge(88, true);
        assert_eq!(one.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        // "8" lights 13 of its 15 cells; "88" twice that.
        assert_eq!(white_pixels(&two), 2 * 13 * SCALE * SCALE);
        assert!(white_pixels(&one) > 0);
        // Corners are see-through, the middle isn't.
        assert_eq!(one[3], 0);
        assert_eq!(two[(16 * 32 + 1) * 4 + 3], 0xFF);
    }
}

