//! Where every byte of RAM is going, for the Memory tab's pie chart, and how
//! careful to be before ending something.

use crate::{AppUsage, MemorySnapshot};

/// One slice of the RAM pie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SliceKind {
    /// A single app (all its processes).
    App(String),
    /// The apps too small to get their own slice; how many.
    OtherApps(usize),
    /// Windows' own processes (services, `svchost`, `dwm`...).
    WindowsProcesses,
    /// Memory no process owns: the Windows kernel, drivers, and memory
    /// shared between apps.
    WindowsKernel,
    /// Kept compressed in RAM by Windows instead of written to disk.
    Compressed,
    /// Files Windows keeps around in case they're needed again. Apps get it
    /// back instantly, so it's as good as free.
    Cache,
    Free,
    /// Inside a group: the members too small for their own slice; how many.
    More(usize),
}

/// A pie slice that can be opened to show what's inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    OtherApps,
    WindowsProcesses,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slice {
    pub kind: SliceKind,
    pub bytes: u64,
}

/// Splits all of RAM into slices that add up exactly to `snap.total`.
///
/// App sizes are their private memory (what they alone use). Whatever in-use
/// memory no process accounts for is the Windows kernel, drivers and shared
/// memory. If the per-app numbers ever add up to more than what Windows says
/// is in use (they're read a moment apart), they're scaled down to fit, so
/// the pie never claims more RAM than the PC has.
pub fn breakdown(snap: &MemorySnapshot, all_apps: &[AppUsage], own_slices: usize) -> Vec<Slice> {
    let in_use = snap.used.saturating_sub(snap.compressed);
    let mut apps: Vec<&AppUsage> = all_apps.iter().filter(|a| !a.system && a.bytes > 0).collect();
    apps.sort_by_key(|a| std::cmp::Reverse(a.bytes));
    let windows_processes: u64 = all_apps.iter().filter(|a| a.system).map(|a| a.bytes).sum();
    let processes: u64 = apps.iter().map(|a| a.bytes).sum::<u64>() + windows_processes;

    // Scale by in_use / processes when the processes overshoot.
    let fit = |bytes: u64| -> u64 {
        if processes > in_use && processes > 0 {
            (bytes as u128 * in_use as u128 / processes as u128) as u64
        } else {
            bytes
        }
    };

    let mut slices = Vec::new();
    for app in apps.iter().take(own_slices) {
        slices.push(Slice { kind: SliceKind::App(app.name.clone()), bytes: fit(app.bytes) });
    }
    let rest = &apps[own_slices.min(apps.len())..];
    if !rest.is_empty() {
        let bytes = rest.iter().map(|a| fit(a.bytes)).sum();
        slices.push(Slice { kind: SliceKind::OtherApps(rest.len()), bytes });
    }
    slices.push(Slice { kind: SliceKind::WindowsProcesses, bytes: fit(windows_processes) });
    // When the processes were scaled down to fit, they already fill all of
    // in-use memory; rounding leftovers go to Free below, not to a sliver here.
    let accounted: u64 = slices.iter().map(|s| s.bytes).sum();
    let kernel = if processes > in_use { 0 } else { in_use.saturating_sub(accounted) };
    slices.push(Slice { kind: SliceKind::WindowsKernel, bytes: kernel });
    slices.push(Slice { kind: SliceKind::Compressed, bytes: snap.compressed.min(snap.used) });
    slices.push(Slice { kind: SliceKind::Cache, bytes: snap.cached.min(snap.total.saturating_sub(snap.used)) });
    // Free is whatever is left, so the slices always add up to all of RAM.
    let taken: u64 = slices.iter().map(|s| s.bytes).sum();
    slices.push(Slice { kind: SliceKind::Free, bytes: snap.total.saturating_sub(taken) });
    slices.retain(|s| s.bytes > 0);
    slices
}

/// The apps inside one slice of [`breakdown`], each its own slice (at most
/// `max`, the rest as [`SliceKind::More`]). They're scaled the same way as
/// the whole pie, so they add up exactly to that slice.
pub fn inside(snap: &MemorySnapshot, all_apps: &[AppUsage], own_slices: usize, group: Group, max: usize) -> Vec<Slice> {
    let whole = breakdown(snap, all_apps, own_slices);
    let group_bytes = whole
        .iter()
        .find(|s| match group {
            Group::OtherApps => matches!(s.kind, SliceKind::OtherApps(_)),
            Group::WindowsProcesses => s.kind == SliceKind::WindowsProcesses,
        })
        .map_or(0, |s| s.bytes);
    let mut members: Vec<&AppUsage> = all_apps
        .iter()
        .filter(|a| a.bytes > 0 && a.system == (group == Group::WindowsProcesses))
        .collect();
    members.sort_by_key(|a| std::cmp::Reverse(a.bytes));
    if group == Group::OtherApps {
        members.drain(..own_slices.min(members.len()));
    }
    let sum: u64 = members.iter().map(|a| a.bytes).sum();
    if group_bytes == 0 || sum == 0 {
        return Vec::new();
    }
    let scale = |bytes: u64| (bytes as u128 * group_bytes as u128 / sum as u128) as u64;
    let own = if members.len() > max { max.saturating_sub(1) } else { members.len() };
    let mut slices: Vec<Slice> =
        members[..own].iter().map(|a| Slice { kind: SliceKind::App(a.name.clone()), bytes: scale(a.bytes) }).collect();
    if members.len() > own {
        // The remainder (including rounding) so the group adds up exactly.
        let taken: u64 = slices.iter().map(|s| s.bytes).sum();
        slices.push(Slice { kind: SliceKind::More(members.len() - own), bytes: group_bytes - taken });
    } else {
        // Rounding leftovers go to the last (smallest) one.
        let before_last: u64 = slices[..slices.len() - 1].iter().map(|s| s.bytes).sum();
        if let Some(last) = slices.last_mut() {
            last.bytes = group_bytes - before_last;
        }
    }
    slices.retain(|s| s.bytes > 0);
    slices
}

/// How careful to be before ending an app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caution {
    /// Never: ending it can crash Windows or lose the desktop.
    Blocked(&'static str),
    /// Don't end it; restart it instead (File Explorer).
    RestartOnly(&'static str),
    /// Allowed, after a clear warning and a second, explicit click.
    Warn(&'static str),
    /// Allowed after the usual confirm.
    Normal,
}

/// Names (lowercase) of security software: ending it leaves the PC unprotected.
const SECURITY: &[&str] = &[
    "defender", "antimalware", "antivirus", "avast", "avg", "norton", "mcafee", "kaspersky", "bitdefender",
    "malwarebytes", "eset", "sophos", "trend micro", "webroot", "security", "firewall",
];
/// Apps where people keep work: ending them can lose what isn't saved.
const WORK: &[&str] = &[
    "word", "excel", "powerpoint", "outlook", "onenote", "visual studio", "code", "notepad", "photoshop",
    "illustrator", "premiere", "after effects", "blender", "obs", "davinci", "resolve", "figma", "unity",
    "unreal", "android studio", "intellij", "pycharm", "rider", "libreoffice", "acrobat", "notion", "obsidian",
];
/// Helpers for hardware: ending them can stop sound, graphics, a mouse or a
/// keyboard from working until the PC restarts.
const HARDWARE: &[&str] = &[
    "nvidia", "amd", "radeon", "realtek", "intel", "logitech", "razer", "corsair", "steelseries", "asus", "msi",
    "dolby", "nahimic", "synaptics", "elan", "audio", "bluetooth", "driver",
];

pub fn caution(app: &AppUsage) -> Caution {
    let name = app.name.to_lowercase();
    let has = |list: &[&str]| list.iter().any(|word| name.contains(word));
    if app.system {
        return Caution::Blocked("Part of Windows. Ending it can crash your PC, so RAM Optimizer won't.");
    }
    if name == "file explorer" || name == "explorer" {
        return Caution::RestartOnly("Runs your taskbar and desktop. Restart it instead of ending it.");
    }
    if has(SECURITY) {
        return Caution::Warn("Security software. Your PC is unprotected until it starts again.");
    }
    if app.foreground {
        return Caution::Warn("You're using this right now. Anything unsaved is lost.");
    }
    if has(WORK) {
        return Caution::Warn("People keep work in this app. Anything unsaved is lost.");
    }
    if has(HARDWARE) {
        return Caution::Warn("Helps run your hardware. Sound, graphics or devices may stop working until you restart.");
    }
    Caution::Normal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GIB, MIB};

    fn snap(used: u64, compressed: u64, cached: u64) -> MemorySnapshot {
        MemorySnapshot { total: 32 * GIB, used, compressed, cached, committed: 0, commit_limit: 0 }
    }

    fn app(name: &str, mib: u64, system: bool) -> AppUsage {
        AppUsage { name: name.into(), bytes: mib * MIB, system, ..Default::default() }
    }

    fn total(slices: &[Slice]) -> u64 {
        slices.iter().map(|s| s.bytes).sum()
    }

    #[test]
    fn slices_add_up_to_all_of_ram() {
        let apps = [app("Chrome", 2_000, false), app("Discord", 800, false), app("Service Host", 400, true)];
        let slices = breakdown(&snap(16 * GIB, 600 * MIB, 9 * GIB), &apps, 1);
        assert_eq!(total(&slices), 32 * GIB);
        assert_eq!(slices[0], Slice { kind: SliceKind::App("Chrome".into()), bytes: 2_000 * MIB });
        assert_eq!(slices[1].kind, SliceKind::OtherApps(1));
        let kernel = slices.iter().find(|s| s.kind == SliceKind::WindowsKernel).unwrap();
        // 16 GB in use - 600 MB compressed - 3.2 GB of processes.
        assert_eq!(kernel.bytes, 16 * GIB - 600 * MIB - 3_200 * MIB);
    }

    #[test]
    fn a_group_opens_into_its_apps_and_adds_up_to_its_slice() {
        let apps: Vec<AppUsage> = (0..20).map(|i| app(&format!("App {i}"), 1_000 - i * 40, false)).collect();
        let windows = [app("Service Host", 400, true), app("Search", 100, true)];
        let all: Vec<AppUsage> = apps.into_iter().chain(windows).collect();
        let snap = snap(20 * GIB, 0, 4 * GIB);
        let whole = breakdown(&snap, &all, 5);
        let other = whole.iter().find(|s| matches!(s.kind, SliceKind::OtherApps(15))).unwrap();

        let inside_other = inside(&snap, &all, 5, Group::OtherApps, 10);
        assert_eq!(total(&inside_other), other.bytes);
        assert_eq!(inside_other.len(), 10);
        assert_eq!(inside_other[0].kind, SliceKind::App("App 5".into()), "starts after the pie's own slices");
        assert_eq!(inside_other[9].kind, SliceKind::More(6));

        let inside_windows = inside(&snap, &all, 5, Group::WindowsProcesses, 10);
        assert_eq!(inside_windows.len(), 2);
        assert_eq!(total(&inside_windows), 500 * MIB);
    }

    #[test]
    fn never_claims_more_than_the_pc_has() {
        // Apps read a moment apart add up to more than Windows says is in use.
        let apps = [app("Huge", 20_000, false), app("Also huge", 10_000, false)];
        let slices = breakdown(&snap(8 * GIB, 0, 4 * GIB), &apps, 5);
        assert_eq!(total(&slices), 32 * GIB);
        let app_bytes: u64 = slices.iter().filter(|s| matches!(s.kind, SliceKind::App(_))).map(|s| s.bytes).sum();
        assert!(app_bytes <= 8 * GIB);
        assert!(slices.iter().all(|s| s.kind != SliceKind::WindowsKernel), "nothing left for the kernel slice");
    }

    #[test]
    fn handles_odd_snapshots() {
        // Cache bigger than what's left, compressed bigger than used, no apps.
        let slices = breakdown(&snap(10 * GIB, 12 * GIB, 30 * GIB), &[], 5);
        assert_eq!(total(&slices), 32 * GIB);
        let empty = breakdown(&MemorySnapshot { total: 0, used: 0, compressed: 0, cached: 0, committed: 0, commit_limit: 0 }, &[], 5);
        assert!(empty.is_empty());
    }

    #[test]
    fn warns_before_ending_anything_important() {
        let named = |name: &str| AppUsage { name: name.into(), ..Default::default() };
        assert!(matches!(caution(&app("Service Host", 10, true)), Caution::Blocked(_)));
        assert!(matches!(caution(&named("File Explorer")), Caution::RestartOnly(_)));
        assert!(matches!(caution(&named("Malwarebytes")), Caution::Warn(m) if m.contains("unprotected")));
        assert!(matches!(caution(&named("Microsoft Word")), Caution::Warn(m) if m.contains("unsaved")));
        assert!(matches!(caution(&named("NVIDIA Container")), Caution::Warn(m) if m.contains("hardware")));
        let mut in_use = named("Spotify");
        in_use.foreground = true;
        assert!(matches!(caution(&in_use), Caution::Warn(m) if m.contains("right now")));
        assert_eq!(caution(&named("Spotify")), Caution::Normal);
    }
}
