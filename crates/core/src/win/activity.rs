//! What apps are doing beyond memory: which have windows (and whether those
//! have frozen), who is talking to the network, and the whole PC's CPU use.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;

use windows_sys::Win32::Foundation::{BOOL, FILETIME, HWND, LPARAM, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCP_STATE_ESTAB, TCP_TABLE_OWNER_PID_ALL,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Performance::{PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW};
use windows_sys::Win32::System::Threading::GetSystemTimes;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowThreadProcessId, IsHungAppWindow, IsWindowVisible, GW_OWNER,
};

/// A process's on-screen windows.
#[derive(Clone, Copy, Default)]
pub struct WindowState {
    /// Has at least one visible, top-level window (one with a taskbar button).
    pub has_window: bool,
    /// One of those windows has stopped answering Windows ("Not responding").
    pub hung: bool,
}

/// Visible top-level windows, by process ID.
pub fn window_states() -> HashMap<u32, WindowState> {
    unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> BOOL {
        let states = unsafe { &mut *(data as *mut HashMap<u32, WindowState>) };
        let visible = unsafe { IsWindowVisible(window) } != 0;
        let owned = unsafe { !GetWindow(window, GW_OWNER).is_null() };
        if visible && !owned {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(window, &mut pid) };
            let state = states.entry(pid).or_default();
            state.has_window = true;
            state.hung |= unsafe { IsHungAppWindow(window) } != 0;
        }
        1 // keep enumerating
    }

    let mut states: HashMap<u32, WindowState> = HashMap::new();
    unsafe { EnumWindows(Some(visit), &mut states as *mut _ as LPARAM) };
    states
}

/// Established TCP connections (IPv4 and IPv6), counted by process ID.
pub fn connections() -> HashMap<u32, u32> {
    let mut counts = HashMap::new();
    for pid in established_pids(AF_INET as u32, size_of::<MIB_TCPROW_OWNER_PID>(), |row| {
        let row = unsafe { &*(row as *const MIB_TCPROW_OWNER_PID) };
        (row.dwState, row.dwOwningPid)
    })
    .into_iter()
    .chain(established_pids(AF_INET6 as u32, size_of::<MIB_TCP6ROW_OWNER_PID>(), |row| {
        let row = unsafe { &*(row as *const MIB_TCP6ROW_OWNER_PID) };
        (row.dwState, row.dwOwningPid)
    })) {
        *counts.entry(pid).or_insert(0) += 1;
    }
    counts
}

/// Owning process IDs of established connections in one address family's
/// table. `read` turns a row into (state, pid).
fn established_pids(family: u32, row_size: usize, read: impl Fn(*const u8) -> (u32, u32)) -> Vec<u32> {
    let mut size = 0u32;
    // First call asks how big the table is; it may grow before the second.
    unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, family, TCP_TABLE_OWNER_PID_ALL, 0) };
    for _ in 0..3 {
        // u32 elements keep the buffer aligned for the table's fields.
        let mut buffer = vec![0u32; (size as usize).div_ceil(4) + 1];
        let mut capacity = (buffer.len() * 4) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                buffer.as_mut_ptr() as *mut c_void,
                &mut capacity,
                0,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if status != NO_ERROR {
            size = capacity;
            continue;
        }
        let count = buffer[0] as usize;
        // Rows start right after the u32 count.
        let rows = unsafe { (buffer.as_ptr() as *const u8).add(4) };
        let end = buffer.len() * 4 - 4;
        return (0..count)
            .take_while(|i| (i + 1) * row_size <= end)
            .map(|i| read(unsafe { rows.add(i * row_size) }))
            .filter(|&(state, _)| state == MIB_TCP_STATE_ESTAB as u32)
            .map(|(_, pid)| pid)
            .collect();
    }
    Vec::new()
}

/// The whole PC's CPU use, from the change in Windows' busy and idle time.
#[derive(Default)]
pub struct SystemCpu {
    last: Option<(u64, u64)>,
}

impl SystemCpu {
    /// Percent busy since the previous call (0 the first time).
    pub fn sample(&mut self) -> f32 {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut idle, mut kernel, mut user) = (zero, zero, zero);
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return 0.0;
        }
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        // Kernel time includes idle time.
        let (idle, total) = (ticks(idle), ticks(kernel) + ticks(user));
        let usage = match self.last.replace((idle, total)) {
            Some((last_idle, last_total)) if total > last_total => {
                let busy = (total - last_total).saturating_sub(idle.saturating_sub(last_idle));
                busy as f32 / (total - last_total) as f32 * 100.0
            }
            _ => 0.0,
        };
        usage.clamp(0.0, 100.0)
    }
}

/// GPU use per process, from the same counters Windows Task Manager reads:
/// one per GPU engine, named like `pid_1234_luid_..._engtype_3D`.
pub struct GpuCounter {
    query: isize,
    counter: isize,
}

impl GpuCounter {
    pub fn new() -> Option<Self> {
        let mut query = 0;
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let path = super::wide("\\GPU Engine(*)\\Utilization Percentage");
        let mut counter = 0;
        if unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) } != 0 {
            unsafe { PdhCloseQuery(query) };
            return None;
        }
        // Utilization is a rate: the first sample only sets the baseline.
        unsafe { PdhCollectQueryData(query) };
        Some(Self { query, counter })
    }

    /// Percent of the GPU each process used since the previous call. An app
    /// busy on several engines (3D, video, copy) counts its busiest one,
    /// like Task Manager.
    pub fn sample(&self) -> HashMap<u32, f32> {
        let mut usage: HashMap<u32, f32> = HashMap::new();
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return usage;
        }
        for (name, percent) in super::hardware::formatted_array(self.counter) {
            let Some(pid) = engine_pid(&name) else { continue };
            let entry = usage.entry(pid).or_insert(0.0);
            *entry = entry.max((percent as f32).clamp(0.0, 100.0));
        }
        usage
    }
}

impl Drop for GpuCounter {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// "pid_1234_luid_0x0_0x1_phys_0_eng_0_engtype_3D" -> 1234.
pub(super) fn engine_pid(instance: &str) -> Option<u32> {
    instance.strip_prefix("pid_")?.split('_').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_pid_from_gpu_engine_names() {
        assert_eq!(engine_pid("pid_1234_luid_0x00000000_0x0000D1F6_phys_0_eng_0_engtype_3D"), Some(1234));
        assert_eq!(engine_pid("_Total"), None);
    }
}
