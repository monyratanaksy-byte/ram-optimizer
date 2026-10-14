//! Check-up: turns facts about the PC into findings, some with a button to
//! fix them (see [`crate::fixes`]).
//!
//! The facts come as `key|value|...` lines (on Windows, read from the
//! firmware tables, registry and display settings), so the rules here can be
//! tested anywhere.

use crate::fixes::{Action, FixId};
use crate::{format_size, to_gb, MemorySnapshot, GIB};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Good,
    Info,
    Warning,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub level: Level,
    pub title: String,
    pub detail: String,
    pub action: Option<Action>,
}

impl Finding {
    fn new(level: Level, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            level,
            title: title.into(),
            detail: detail.into(),
            action: None,
        }
    }

    fn with(mut self, action: Option<Action>) -> Self {
        self.action = action;
        self
    }
}

#[derive(Debug, Default, PartialEq)]
struct Stick {
    capacity: u64,
    /// Highest speed the stick reports, in MT/s.
    rated: u32,
    /// Speed it currently runs at, in MT/s.
    configured: u32,
    part: String,
}

#[derive(Debug, Default)]
struct Facts {
    sticks: Vec<Stick>,
    slots: Option<u32>,
    auto_page_file: Option<bool>,
    compression: Option<bool>,
    /// Laptops pick RAM speed themselves and rarely offer XMP or EXPO.
    laptop: bool,
    /// Power plan or mode: saver, efficiency, balanced, better, best or high.
    power: Option<String>,
    on_battery: bool,
    /// Each screen's current and highest refresh rate, in Hz.
    displays: Vec<(u32, u32)>,
    gpus: Vec<String>,
    /// Games seen running, and whether they're set to the gaming graphics card.
    games: Vec<(String, bool)>,
    background_recording: Option<bool>,
    game_mode: Option<bool>,
    gpu_scheduling: Option<bool>,
    /// System drive, free and total bytes.
    disk: Option<(String, u64, u64)>,
    /// Fixes that can be undone.
    undo: Vec<FixId>,
}

/// SMBIOS chassis types for portable PCs (laptop, notebook, convertible...).
const PORTABLE_CHASSIS: &[u32] = &[8, 9, 10, 14, 30, 31, 32];

fn parse(lines: &str) -> Facts {
    let mut facts = Facts::default();
    for line in lines.lines() {
        let fields: Vec<&str> = line.trim().split('|').collect();
        match fields.as_slice() {
            ["stick", capacity, rated, configured, part, ..] => facts.sticks.push(Stick {
                capacity: capacity.parse().unwrap_or(0),
                rated: rated.parse().unwrap_or(0),
                configured: configured.parse().unwrap_or(0),
                part: part.trim().to_string(),
            }),
            ["slots", count] => facts.slots = count.parse().ok().filter(|&n| n > 0),
            ["autopagefile", value] => facts.auto_page_file = parse_bool(value),
            ["compression", value] => facts.compression = parse_bool(value),
            ["power", mode] => facts.power = Some(mode.trim().to_string()),
            ["battery", value] => facts.on_battery = parse_bool(value) == Some(true),
            ["display", _name, current, max] => {
                if let (Ok(current), Ok(max)) = (current.parse(), max.parse()) {
                    facts.displays.push((current, max));
                }
            }
            ["gpu", name] => facts.gpus.push(name.trim().to_string()),
            ["game", path, on_gpu] => facts.games.push((game_name(path), parse_bool(on_gpu) == Some(true))),
            ["recording", value] => facts.background_recording = parse_bool(value),
            ["gamemode", value] => facts.game_mode = parse_bool(value),
            ["hags", value] => facts.gpu_scheduling = parse_bool(value),
            ["disk", drive, free, total] => {
                if let (Ok(free), Ok(total)) = (free.parse(), total.parse()) {
                    facts.disk = Some((drive.to_string(), free, total));
                }
            }
            ["undo", key] => facts.undo.extend(FixId::from_key(key.trim())),
            ["chassis", types] => {
                facts.laptop = types
                    .split(',')
                    .filter_map(|t| t.trim().parse::<u32>().ok())
                    .any(|t| PORTABLE_CHASSIS.contains(&t));
            }
            _ => {}
        }
    }
    facts
}

/// "C:\\Riot Games\\VALORANT\\live\\VALORANT.exe" -> "VALORANT".
fn game_name(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match file.len().checked_sub(4).and_then(|i| Some((i, file.get(i..)?))) {
        Some((i, ext)) if ext.eq_ignore_ascii_case(".exe") => file[..i].to_string(),
        _ => file.to_string(),
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Collects the raw facts. Takes a second or two on Windows, so call it off
/// the UI thread. Elsewhere it returns demo facts.
pub fn gather_facts() -> String {
    #[cfg(windows)]
    let memory = crate::win::checkup_facts();
    #[cfg(not(windows))]
    let memory = {
        std::thread::sleep(std::time::Duration::from_millis(800));
        [
            "stick|17179869184|5600|4800|CMK32GX5M2B5600C36",
            "stick|17179869184|5600|4800|CMK32GX5M2B5600C36",
            "slots|4",
            "autopagefile|True",
            "compression|True",
        ]
        .join("\n")
            + "\n"
    };
    memory + &crate::fixes::facts()
}

/// Speed findings: power, graphics, screen, Game Bar, disk. Fixable ones
/// come with a Fix button, and with Undo once fixed.
fn performance(facts: &Facts) -> Vec<Finding> {
    let mut findings = Vec::new();
    let undo = |id: FixId| facts.undo.contains(&id).then_some(Action::Undo(id));
    let fix = |id: FixId| Some(Action::Fix(id));

    match facts.power.as_deref() {
        Some("best") => findings.push(
            Finding::new(Level::Good, "Power mode: Best performance", "Your PC can run at full speed.")
                .with(undo(FixId::PowerMode)),
        ),
        Some("high") => findings.push(Finding::new(Level::Good, "Power plan: High performance", "Your PC can run at full speed.")),
        Some("saver") => findings.push(
            Finding::new(Level::Warning, "Power saver is on", "Your PC runs slower to save energy. Best performance lets games run at full speed.")
                .with(fix(FixId::PowerMode)),
        ),
        Some(mode) => {
            let (level, name) = match mode {
                "better" => (Level::Info, "Better performance"),
                "efficiency" => (Level::Warning, "Best power efficiency"),
                _ => (Level::Warning, "Balanced"),
            };
            findings.push(
                Finding::new(
                    level,
                    format!("Power mode: {name}"),
                    "Windows holds back speed to save power. Best performance lets games run faster (fans may get louder).",
                )
                .with(fix(FixId::PowerMode)),
            );
        }
        None => {}
    }
    if facts.on_battery {
        findings.push(Finding::new(Level::Info, "Running on battery", "Laptops slow down on battery. Plug in when you play."));
    }

    let several = facts.displays.len() > 1;
    let mut offered_undo = false;
    for (i, &(current, max)) in facts.displays.iter().enumerate() {
        let screen = if several { format!("Screen {}", i + 1) } else { "Screen".to_string() };
        if max >= 75 && current < max {
            findings.push(
                Finding::new(
                    Level::Warning,
                    format!("{screen} at {current} Hz, can do {max} Hz"),
                    "A higher refresh rate makes games and scrolling smoother.",
                )
                .with(fix(FixId::RefreshRate)),
            );
        } else if max >= 75 {
            let action = if offered_undo { None } else { undo(FixId::RefreshRate) };
            offered_undo |= action.is_some();
            findings.push(Finding::new(Level::Good, format!("{screen} at {current} Hz"), "Its fastest refresh rate.").with(action));
        }
    }

    if facts.gpus.len() > 1 {
        let gaming = facts
            .gpus
            .iter()
            .find(|name| ["NVIDIA", "GeForce", "Radeon RX", "Arc"].iter().any(|brand| name.contains(brand)))
            .cloned()
            .unwrap_or_else(|| "gaming graphics card".to_string());
        let missing: Vec<&str> = facts.games.iter().filter(|(_, on_gpu)| !on_gpu).map(|(name, _)| name.as_str()).collect();
        if facts.games.is_empty() {
            findings.push(Finding::new(
                Level::Info,
                "Two graphics chips",
                format!("Play a game once, then check again to make sure games use the {gaming}."),
            ));
        } else if !missing.is_empty() {
            let title = match missing.len() {
                1 => format!("{} may use the built-in graphics", missing[0]),
                n => format!("{n} games may use the built-in graphics"),
            };
            findings.push(
                Finding::new(Level::Warning, title, format!("Set them to use the {gaming} for more FPS ({}).", missing.join(", ")))
                    .with(fix(FixId::GamesOnGpu)),
            );
        } else {
            let names: Vec<&str> = facts.games.iter().map(|(name, _)| name.as_str()).collect();
            findings.push(
                Finding::new(Level::Good, format!("Games use the {gaming}"), names.join(", ")).with(undo(FixId::GamesOnGpu)),
            );
        }
    }

    match facts.background_recording {
        Some(true) => findings.push(
            Finding::new(
                Level::Warning,
                "Game Bar records in the background",
                "It keeps recording your games so you can save the last moments. That costs FPS.",
            )
            .with(fix(FixId::BackgroundRecording)),
        ),
        Some(false) => findings.push(
            Finding::new(Level::Good, "Background recording is off", "Game Bar isn't recording your games.")
                .with(undo(FixId::BackgroundRecording)),
        ),
        None => {}
    }

    match facts.game_mode {
        Some(false) => findings.push(
            Finding::new(Level::Warning, "Windows Game Mode is off", "It gives the game you're playing priority over background tasks.")
                .with(fix(FixId::GameMode)),
        ),
        Some(true) => findings.push(
            Finding::new(Level::Good, "Windows Game Mode is on", "Games get priority over background tasks.").with(undo(FixId::GameMode)),
        ),
        None => {}
    }

    match facts.gpu_scheduling {
        Some(false) => findings.push(
            Finding::new(
                Level::Info,
                "Hardware GPU scheduling is off",
                "Can lower lag and raise FPS on newer graphics cards. Needs Admin mode and a restart.",
            )
            .with(fix(FixId::GpuScheduling)),
        ),
        Some(true) => findings.push(
            Finding::new(Level::Good, "Hardware GPU scheduling is on", "Your graphics card manages its own work.")
                .with(undo(FixId::GpuScheduling)),
        ),
        None => {}
    }

    if let Some((drive, free, total)) = &facts.disk {
        let share = *free as f64 / (*total).max(1) as f64;
        let storage = Some(Action::Open("ms-settings:storagesense".into()));
        let title = format!("{} free on {drive}", format_size(*free));
        if share < 0.10 || *free < 15 * GIB {
            findings.push(
                Finding::new(Level::Warning, format!("Only {title}"), "Windows and games slow down when the drive is nearly full. Free up space in Storage settings.")
                    .with(storage),
            );
        } else if share < 0.15 {
            findings.push(Finding::new(Level::Info, title, "Getting full. Keep at least 15% free so Windows stays quick.").with(storage));
        } else {
            findings.push(Finding::new(Level::Good, title, "Plenty of room."));
        }
    }

    findings
}

/// Builds the findings from the raw facts and the current memory snapshot.
pub fn evaluate(lines: &str, snap: &MemorySnapshot) -> Vec<Finding> {
    let facts = parse(lines);
    let mut findings = performance(&facts);

    // Amount of RAM.
    let total_gb = to_gb(snap.total);
    if snap.total < 8 * GIB {
        findings.push(Finding::new(
            Level::Warning,
            format!("{total_gb:.0} GB of RAM"),
            "That's tight for modern apps and games. 16 GB is a comfortable minimum today.",
        ));
    } else {
        findings.push(Finding::new(Level::Good, format!("{total_gb:.0} GB of RAM"), "Enough for most apps and games."));
    }

    // Sticks, channels and speed.
    let sticks = &facts.sticks;
    if let [stick] = sticks.as_slice() {
        let slots = facts.slots.map(|n| format!(" (1 of {n} slots used)")).unwrap_or_default();
        let model = if stick.part.is_empty() {
            String::new()
        } else {
            format!(" Yours is {} ({}).", stick.part, format_size(stick.capacity))
        };
        findings.push(Finding::new(
            Level::Warning,
            format!("One memory stick{slots}"),
            format!(
                "Your RAM runs in single-channel mode, which can be noticeably slower in games. A matching second stick (same size and speed) doubles memory bandwidth.{model}"
            ),
        ));
    } else if sticks.len() > 1 {
        let slots = facts.slots.map(|n| format!(" ({} of {n} slots used)", sticks.len())).unwrap_or_default();
        findings.push(Finding::new(Level::Good, format!("{} memory sticks{slots}", sticks.len()), "Running in multi-channel mode."));
        let first = &sticks[0];
        if sticks.iter().any(|s| s.capacity != first.capacity || s.part != first.part) {
            findings.push(Finding::new(
                Level::Info,
                "Mixed memory sticks",
                "Your sticks differ in size or model. That works, but matched pairs are faster and more stable.",
            ));
        }
    }

    let configured = sticks.iter().map(|s| s.configured).filter(|&v| v > 0).min();
    let rated = sticks.iter().map(|s| s.rated).filter(|&v| v > 0).min();
    match (configured, rated) {
        (Some(running), Some(rated)) if facts.laptop && (running as f32) < rated as f32 * 0.95 => {
            findings.push(Finding::new(
                Level::Info,
                format!("RAM runs at {running} MT/s, rated {rated}"),
                "Laptops set memory speed themselves and almost never offer XMP or EXPO. The difference is small, so there's nothing to do here.",
            ));
        }
        (Some(running), Some(rated)) if (running as f32) < rated as f32 * 0.95 => {
            findings.push(Finding::new(
                Level::Warning,
                format!("RAM runs at {running} MT/s, rated {rated}"),
                "It's slower than it can go. Turn on XMP (Intel) or EXPO (AMD) in your BIOS to run it at full speed.",
            ));
        }
        (Some(running), _) if facts.laptop => findings.push(Finding::new(
            Level::Good,
            format!("RAM runs at {running} MT/s"),
            "Set automatically by your laptop.",
        )),
        (Some(running), _) => findings.push(Finding::new(
            Level::Info,
            format!("RAM runs at {running} MT/s"),
            "If the box your RAM came in lists a higher speed, turn on XMP or EXPO in your BIOS.",
        )),
        _ => {}
    }

    // Page file.
    let page_file = snap.commit_limit.saturating_sub(snap.total);
    if snap.commit_limit > 0 && page_file < GIB / 2 {
        findings.push(Finding::new(
            Level::Warning,
            "Page file is off",
            "When RAM fills up, apps will crash instead of slowing down. Let Windows manage the page file size.",
        ));
    } else if facts.auto_page_file == Some(false) {
        findings.push(Finding::new(
            Level::Info,
            format!("Custom page file ({})", format_size(page_file)),
            "Letting Windows manage its size is usually the safest choice.",
        ));
    } else if snap.commit_limit > 0 {
        findings.push(Finding::new(Level::Good, "Page file managed by Windows", "Apps have room to spill over safely."));
    }

    if snap.commit_ratio() > 0.85 {
        findings.push(Finding::new(
            Level::Warning,
            format!("{:.0}% of the commit limit in use", snap.commit_ratio() * 100.0),
            "Programs have reserved almost all RAM plus page file. Close something or enlarge the page file.",
        ));
    }

    // Memory compression.
    match facts.compression {
        Some(true) => findings.push(Finding::new(Level::Good, "Memory compression is on", "Windows squeezes rarely used memory instead of writing it to disk.")),
        Some(false) => findings.push(Finding::new(
            Level::Warning,
            "Memory compression is off",
            "It's on by default in Windows 10 and 11, so a tweak tool probably turned it off. Turning it back on lets Windows fit more in RAM.",
        )),
        None => {}
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(total_gb: u64, page_file_gb: u64) -> MemorySnapshot {
        MemorySnapshot {
            total: total_gb * GIB,
            used: total_gb * GIB / 2,
            compressed: 0,
            cached: 0,
            committed: total_gb * GIB / 2,
            commit_limit: (total_gb + page_file_gb) * GIB,
        }
    }

    fn titles(findings: &[Finding], level: Level) -> Vec<String> {
        findings.iter().filter(|f| f.level == level).map(|f| f.title.clone()).collect()
    }

    #[test]
    fn healthy_setup() {
        let lines = "stick|17179869184|6000|6000|KF560C36-16\nstick|17179869184|6000|6000|KF560C36-16\nslots|4\nautopagefile|True\ncompression|True";
        let findings = evaluate(lines, &snapshot(32, 8));
        assert!(titles(&findings, Level::Warning).is_empty(), "{findings:?}");
        assert!(titles(&findings, Level::Good).contains(&"2 memory sticks (2 of 4 slots used)".to_string()));
    }

    #[test]
    fn flags_common_problems() {
        let lines = "stick|8589934592|3200|2133|ABC\nslots|2\ncompression|False";
        let warnings = titles(&evaluate(lines, &snapshot(8, 0)), Level::Warning);
        assert!(warnings.contains(&"One memory stick (1 of 2 slots used)".to_string()));
        assert!(warnings.contains(&"RAM runs at 2133 MT/s, rated 3200".to_string()));
        assert!(warnings.contains(&"Page file is off".to_string()));
        assert!(warnings.contains(&"Memory compression is off".to_string()));
    }

    #[test]
    fn laptops_get_no_bios_advice() {
        let lines = "stick|17179869184|5600|5200|M425R2GA3BB0-CWMOD\nslots|2\nchassis|10";
        let findings = evaluate(lines, &snapshot(16, 8));
        let speed = findings.iter().find(|f| f.title.starts_with("RAM runs at")).unwrap();
        assert_eq!(speed.level, Level::Info);
        assert!(!speed.detail.contains("BIOS"));
        let stick = findings.iter().find(|f| f.title.starts_with("One memory stick")).unwrap();
        assert!(stick.detail.contains("M425R2GA3BB0-CWMOD (16.0 GB)"));
    }

    fn find<'a>(findings: &'a [Finding], title: &str) -> &'a Finding {
        findings.iter().find(|f| f.title.starts_with(title)).unwrap_or_else(|| panic!("no {title:?} in {findings:?}"))
    }

    #[test]
    fn offers_fixes_for_slow_settings() {
        let lines = "power|balanced\ndisplay|\\\\.\\DISPLAY1|60|165\ngpu|AMD Radeon(TM) Graphics\ngpu|NVIDIA GeForce RTX 4050 Laptop GPU\n\
            game|C:\\Riot Games\\VALORANT\\live\\VALORANT.exe|False\nrecording|True\ngamemode|False\nhags|False\ndisk|C:|8000000000|500000000000";
        let findings = evaluate(lines, &snapshot(16, 8));
        assert_eq!(find(&findings, "Power mode: Balanced").action, Some(Action::Fix(FixId::PowerMode)));
        assert_eq!(find(&findings, "Screen at 60 Hz, can do 165 Hz").action, Some(Action::Fix(FixId::RefreshRate)));
        let games = find(&findings, "VALORANT may use the built-in graphics");
        assert!(games.detail.contains("NVIDIA GeForce RTX 4050"));
        assert_eq!(find(&findings, "Game Bar records").action, Some(Action::Fix(FixId::BackgroundRecording)));
        assert_eq!(find(&findings, "Windows Game Mode is off").action, Some(Action::Fix(FixId::GameMode)));
        assert_eq!(find(&findings, "Hardware GPU scheduling is off").level, Level::Info);
        let disk = find(&findings, "Only 7.5 GB free on C:");
        assert_eq!(disk.action, Some(Action::Open("ms-settings:storagesense".into())));
    }

    #[test]
    fn offers_undo_once_fixed() {
        let lines = "power|best\nundo|power\ndisplay|A|165|165\ndisplay|B|144|144\nundo|refresh\nrecording|False\ngamemode|True";
        let findings = evaluate(lines, &snapshot(16, 8));
        assert_eq!(find(&findings, "Power mode: Best").action, Some(Action::Undo(FixId::PowerMode)));
        assert_eq!(find(&findings, "Screen 1 at 165 Hz").action, Some(Action::Undo(FixId::RefreshRate)));
        assert_eq!(find(&findings, "Screen 2 at 144 Hz").action, None);
        assert_eq!(find(&findings, "Background recording is off").action, None);
        assert_eq!(find(&findings, "Windows Game Mode is on").action, None);
    }

    #[test]
    fn plain_60_hz_screens_and_single_gpus_say_nothing() {
        let findings = evaluate("display|A|60|60\ngpu|Intel(R) UHD Graphics\ngame|x.exe|False", &snapshot(16, 8));
        assert!(!findings.iter().any(|f| f.title.contains("Hz") || f.title.contains("graphics")), "{findings:?}");
    }

    #[test]
    fn ignores_garbage() {
        let findings = evaluate("nonsense\nstick|x|y\n", &snapshot(16, 4));
        assert!(!findings.is_empty());
    }
}
