//! One-click fixes from the check-up, and undoing them.
//!
//! Each fix saves the setting it replaced in `undo.ini` (next to the
//! settings), so Undo puts it back even after a restart. Windows does the
//! actual work in `win::perf`; elsewhere a demo stands in.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FixId {
    PowerMode,
    RefreshRate,
    GamesOnGpu,
    BackgroundRecording,
    GameMode,
    GpuScheduling,
}

impl FixId {
    pub const ALL: [FixId; 6] = [
        FixId::PowerMode,
        FixId::RefreshRate,
        FixId::GamesOnGpu,
        FixId::BackgroundRecording,
        FixId::GameMode,
        FixId::GpuScheduling,
    ];

    pub fn key(self) -> &'static str {
        match self {
            FixId::PowerMode => "power",
            FixId::RefreshRate => "refresh",
            FixId::GamesOnGpu => "gpu",
            FixId::BackgroundRecording => "recording",
            FixId::GameMode => "gamemode",
            FixId::GpuScheduling => "hags",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|id| id.key() == key)
    }

    fn done(self) -> &'static str {
        match self {
            FixId::PowerMode => "Power mode set to Best performance",
            FixId::RefreshRate => "Screen set to its fastest refresh rate",
            FixId::GamesOnGpu => "Games set to use the gaming graphics card",
            FixId::BackgroundRecording => "Background recording turned off",
            FixId::GameMode => "Windows Game Mode turned on",
            FixId::GpuScheduling => "GPU scheduling on. Restart your PC to finish",
        }
    }

    fn undone(self) -> &'static str {
        match self {
            FixId::PowerMode => "Power mode put back",
            FixId::RefreshRate => "Refresh rate put back",
            FixId::GamesOnGpu => "Graphics card choice put back",
            FixId::BackgroundRecording => "Background recording turned back on",
            FixId::GameMode => "Windows Game Mode put back",
            FixId::GpuScheduling => "GPU scheduling put back. Restart your PC to finish",
        }
    }
}

/// What a check-up button does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Fix(FixId),
    Undo(FixId),
    /// Opens a Windows Settings page (an `ms-settings:` link).
    Open(String),
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Action::Fix(_) => "Fix",
            Action::Undo(_) => "Undo",
            Action::Open(_) => "Open",
        }
    }

    /// Round-trips through the UI as a string.
    pub fn id(&self) -> String {
        match self {
            Action::Fix(id) => format!("fix:{}", id.key()),
            Action::Undo(id) => format!("undo:{}", id.key()),
            Action::Open(uri) => format!("open:{uri}"),
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        let (kind, rest) = id.split_once(':')?;
        match kind {
            "fix" => FixId::from_key(rest).map(Action::Fix),
            "undo" => FixId::from_key(rest).map(Action::Undo),
            // Only Settings pages, never arbitrary programs or websites.
            "open" if rest.starts_with("ms-settings:") => Some(Action::Open(rest.to_string())),
            _ => None,
        }
    }
}

/// The settings each fix replaced, by fix.
#[derive(Debug, Default, PartialEq)]
pub struct UndoStore {
    entries: BTreeMap<FixId, String>,
}

impl UndoStore {
    fn path() -> Option<PathBuf> {
        Some(Settings::default_path()?.with_file_name("undo.ini"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path().ok_or("No settings folder")?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        fs::write(path, self.to_text()).map_err(|e| e.to_string())
    }

    pub fn parse(text: &str) -> Self {
        let entries = text
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once('=')?;
                Some((FixId::from_key(key.trim())?, value.to_string()))
            })
            .collect();
        Self { entries }
    }

    pub fn to_text(&self) -> String {
        self.entries.iter().map(|(id, value)| format!("{}={value}\n", id.key())).collect()
    }

    pub fn contains(&self, id: FixId) -> bool {
        self.entries.contains_key(&id)
    }

    pub fn ids(&self) -> impl Iterator<Item = FixId> + '_ {
        self.entries.keys().copied()
    }

    /// Remembers what a fix replaced. A second fix keeps the original, except
    /// for games, where each fix may cover new ones.
    pub fn record(&mut self, id: FixId, previous: String) {
        match self.entries.get_mut(&id) {
            Some(existing) if id == FixId::GamesOnGpu && !previous.is_empty() => {
                existing.push('|');
                existing.push_str(&previous);
            }
            Some(_) => {}
            None => {
                self.entries.insert(id, previous);
            }
        }
    }

    pub fn take(&mut self, id: FixId) -> Option<String> {
        self.entries.remove(&id)
    }
}

/// Runs a check-up button. Returns a message for the status line.
pub fn run(action: &Action) -> Result<String, String> {
    match action {
        Action::Open(uri) => {
            platform::open(uri)?;
            Ok("Opened Settings".into())
        }
        Action::Fix(id) => {
            let previous = platform::apply(*id)?;
            let mut store = UndoStore::load();
            store.record(*id, previous);
            store.save()?;
            Ok(id.done().into())
        }
        Action::Undo(id) => {
            let mut store = UndoStore::load();
            let previous = store.take(*id).ok_or("Nothing to undo")?;
            platform::undo(*id, &previous)?;
            store.save()?;
            Ok(id.undone().into())
        }
    }
}

/// Fact lines for the check-up (see `checkup::evaluate`).
pub fn facts() -> String {
    let mut lines = platform::facts();
    for id in UndoStore::load().ids() {
        lines += &format!("undo|{}\n", id.key());
    }
    lines
}

#[cfg(windows)]
use crate::win::perf as platform;

#[cfg(not(windows))]
use demo as platform;

/// A pretend PC for the demo, with a few things worth fixing.
#[cfg(not(windows))]
mod demo {
    use std::sync::Mutex;

    use super::FixId;

    struct Pc {
        power: &'static str,
        hz: u32,
        game_on_gpu: bool,
        recording: bool,
        game_mode: bool,
        gpu_scheduling: bool,
    }

    static PC: Mutex<Pc> = Mutex::new(Pc {
        power: "balanced",
        hz: 60,
        game_on_gpu: false,
        recording: true,
        game_mode: true,
        gpu_scheduling: false,
    });

    const MAX_HZ: u32 = 165;

    pub fn facts() -> String {
        let pc = PC.lock().unwrap();
        [
            format!("power|{}", pc.power),
            format!("display|\\\\.\\DISPLAY1|{}|{MAX_HZ}", pc.hz),
            "gpu|AMD Radeon(TM) Graphics".into(),
            "gpu|NVIDIA GeForce RTX 4050 Laptop GPU".into(),
            format!("game|C:\\Riot Games\\VALORANT\\live\\VALORANT.exe|{}", truth(pc.game_on_gpu)),
            format!("recording|{}", truth(pc.recording)),
            format!("gamemode|{}", truth(pc.game_mode)),
            format!("hags|{}", truth(pc.gpu_scheduling)),
            "disk|C:|41000000000|511000000000".into(),
        ]
        .join("\n")
            + "\n"
    }

    fn truth(value: bool) -> &'static str {
        if value { "True" } else { "False" }
    }

    pub fn apply(id: FixId) -> Result<String, String> {
        let mut pc = PC.lock().unwrap();
        let previous = match id {
            FixId::PowerMode => std::mem::replace(&mut pc.power, "best").to_string(),
            FixId::RefreshRate => std::mem::replace(&mut pc.hz, MAX_HZ).to_string(),
            FixId::GamesOnGpu => truth(std::mem::replace(&mut pc.game_on_gpu, true)).into(),
            FixId::BackgroundRecording => truth(std::mem::replace(&mut pc.recording, false)).into(),
            FixId::GameMode => truth(std::mem::replace(&mut pc.game_mode, true)).into(),
            FixId::GpuScheduling => truth(std::mem::replace(&mut pc.gpu_scheduling, true)).into(),
        };
        Ok(previous)
    }

    pub fn undo(id: FixId, previous: &str) -> Result<(), String> {
        let mut pc = PC.lock().unwrap();
        let flag = previous == "True";
        match id {
            FixId::PowerMode => pc.power = if previous == "best" { "best" } else { "balanced" },
            FixId::RefreshRate => pc.hz = previous.parse().unwrap_or(60),
            FixId::GamesOnGpu => pc.game_on_gpu = flag,
            FixId::BackgroundRecording => pc.recording = flag,
            FixId::GameMode => pc.game_mode = flag,
            FixId::GpuScheduling => pc.gpu_scheduling = flag,
        }
        Ok(())
    }

    pub fn open(_uri: &str) -> Result<(), String> {
        Err("Settings only opens on Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_round_trip() {
        for action in [
            Action::Fix(FixId::PowerMode),
            Action::Undo(FixId::GamesOnGpu),
            Action::Open("ms-settings:storagesense".into()),
        ] {
            assert_eq!(Action::parse(&action.id()), Some(action));
        }
        assert_eq!(Action::parse("open:https://example.com"), None);
        assert_eq!(Action::parse("fix:nonsense"), None);
    }

    #[test]
    fn undo_store_keeps_the_original() {
        let mut store = UndoStore::default();
        store.record(FixId::PowerMode, "balanced".into());
        store.record(FixId::PowerMode, "best".into());
        store.record(FixId::GamesOnGpu, "a.exe\t".into());
        store.record(FixId::GamesOnGpu, "b.exe\tGpuPreference=1;".into());
        let store = UndoStore::parse(&store.to_text());
        assert_eq!(store.entries.get(&FixId::PowerMode).map(String::as_str), Some("balanced"));
        assert_eq!(
            store.entries.get(&FixId::GamesOnGpu).map(String::as_str),
            Some("a.exe\t|b.exe\tGpuPreference=1;")
        );
    }
}
