//! Hardware readings without a kernel driver: what Windows itself exposes.
//!
//! - GPU temperature, fan speed and memory size come from the graphics driver
//!   through D3DKMT, the same source Windows Task Manager uses.
//! - "CPU" temperature comes from Windows' ACPI thermal zones. On most PCs that
//!   is a board sensor near the CPU, not the chip itself: exact CPU readings
//!   need a kernel driver (WinRing0), which Windows Defender blocks as
//!   vulnerable, so this app doesn't use one.
//! - Clock speed, GPU memory use and per-app GPU memory come from performance
//!   counters; disk space, battery and uptime from ordinary Windows calls.

use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo, D3DKMT_ADAPTERINFO, D3DKMT_ADAPTER_PERFDATA,
    D3DKMT_ADAPTER_PERFDATACAPS, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS2, D3DKMT_QUERYADAPTERINFO,
    D3DKMT_SEGMENTSIZEINFO, KMTQAITYPE_ADAPTERPERFDATA, KMTQAITYPE_ADAPTERPERFDATA_CAPS, KMTQAITYPE_GETSEGMENTSIZE,
    KMTQUERYADAPTERINFOTYPE,
};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_MORE_DATA,
};
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

use super::wide;
use crate::Battery;

/// Performance counters read once a second, all in one query.
pub struct Counters {
    query: isize,
    thermal: Option<isize>,
    cpu_performance: Option<isize>,
    cpu_frequency: Option<isize>,
    vram_used: Option<isize>,
    process_vram: Option<isize>,
}

impl Counters {
    pub fn new() -> Option<Self> {
        let mut query = 0;
        if unsafe { PdhOpenQueryW(null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: &str| {
            let path = wide(path);
            let mut counter = 0;
            (unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) } == 0).then_some(counter)
        };
        let counters = Self {
            query,
            thermal: add("\\Thermal Zone Information(*)\\Temperature"),
            cpu_performance: add("\\Processor Information(_Total)\\% Processor Performance"),
            cpu_frequency: add("\\Processor Information(_Total)\\Processor Frequency"),
            vram_used: add("\\GPU Adapter Memory(*)\\Dedicated Usage"),
            process_vram: add("\\GPU Process Memory(*)\\Dedicated Usage"),
        };
        // Rate counters need a first sample to compare against.
        unsafe { PdhCollectQueryData(query) };
        Some(counters)
    }

    /// Takes a new sample of every counter; call once per scan.
    pub fn collect(&self) {
        unsafe { PdhCollectQueryData(self.query) };
    }

    /// Dedicated GPU memory of each process.
    pub fn process_vram(&self) -> HashMap<u32, u64> {
        let mut usage = HashMap::new();
        for (name, bytes) in self.process_vram.map(formatted_array).unwrap_or_default() {
            if let Some(pid) = super::activity::engine_pid(&name) {
                *usage.entry(pid).or_insert(0) += bytes.max(0.0) as u64;
            }
        }
        usage
    }

    /// The warmest thermal zone, in °C.
    pub fn cpu_temp(&self) -> Option<f32> {
        self.thermal
            .map(formatted_array)?
            .into_iter()
            .map(|(_, kelvin)| kelvin as f32 - 273.15)
            // Unpopulated zones report 0 K; real readings are well above 0 °C.
            .filter(|&celsius| (1.0..130.0).contains(&celsius))
            .reduce(f32::max)
    }

    /// Current and base clock speed in MHz. The current speed is the base
    /// times how hard the CPU is boosting, like Task Manager's "Speed".
    pub fn cpu_mhz(&self) -> (Option<u32>, Option<u32>) {
        let base = self.cpu_frequency.and_then(formatted_value).filter(|&mhz| mhz > 0.0);
        let performance = self.cpu_performance.and_then(formatted_value);
        let current = base.zip(performance).map(|(base, percent)| (base * percent / 100.0) as u32);
        (current, base.map(|mhz| mhz as u32))
    }

    pub fn vram_used(&self) -> Option<u64> {
        let adapters = self.vram_used.map(formatted_array)?;
        (!adapters.is_empty()).then(|| adapters.iter().map(|(_, bytes)| bytes.max(0.0) as u64).sum())
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

fn formatted_value(counter: isize) -> Option<f64> {
    let mut value: PDH_FMT_COUNTERVALUE = unsafe { zeroed() };
    (unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, null_mut(), &mut value) } == 0)
        .then_some(unsafe { value.Anonymous.doubleValue })
}

/// Every instance of a wildcard counter, as (instance name, value).
pub fn formatted_array(counter: isize) -> Vec<(String, f64)> {
    let (mut size, mut count) = (0u32, 0u32);
    let status = unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, null_mut()) };
    if status != PDH_MORE_DATA || size == 0 {
        return Vec::new();
    }
    // u64 elements keep the buffer aligned for the items' doubles.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let items = buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
    if unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) } != 0 {
        return Vec::new();
    }
    (0..count as usize)
        .map(|i| {
            let item = unsafe { &*items.add(i) };
            (unsafe { wide_to_string(item.szName) }, unsafe { item.FmtValue.Anonymous.doubleValue })
        })
        .collect()
}

unsafe fn wide_to_string(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
}

/// What the graphics driver reports for the warmest GPU.
#[derive(Default)]
pub struct GpuSensors {
    pub temp: Option<f32>,
    pub hot_at: Option<f32>,
    pub fan_rpm: Option<u32>,
    /// Dedicated memory of the biggest GPU.
    pub vram_total: Option<u64>,
}

pub fn gpu_sensors() -> GpuSensors {
    let mut sensors = GpuSensors::default();
    let mut list = D3DKMT_ENUMADAPTERS2 { NumAdapters: 0, pAdapters: null_mut() };
    if unsafe { D3DKMTEnumAdapters2(&mut list) } != 0 || list.NumAdapters == 0 {
        return sensors;
    }
    let mut adapters: Vec<D3DKMT_ADAPTERINFO> = vec![unsafe { zeroed() }; list.NumAdapters as usize];
    list.pAdapters = adapters.as_mut_ptr();
    if unsafe { D3DKMTEnumAdapters2(&mut list) } != 0 {
        return sensors;
    }
    adapters.truncate(list.NumAdapters as usize);

    for adapter in &adapters {
        let mut perf: D3DKMT_ADAPTER_PERFDATA = unsafe { zeroed() };
        if query(adapter.hAdapter, KMTQAITYPE_ADAPTERPERFDATA, &mut perf) && perf.Temperature > 0 {
            // Deci-degrees Celsius.
            let temp = perf.Temperature as f32 / 10.0;
            if sensors.temp.is_none_or(|warmest| temp > warmest) {
                sensors.temp = Some(temp);
                sensors.fan_rpm = (perf.FanRPM > 0).then_some(perf.FanRPM);
                let mut caps: D3DKMT_ADAPTER_PERFDATACAPS = unsafe { zeroed() };
                sensors.hot_at = (query(adapter.hAdapter, KMTQAITYPE_ADAPTERPERFDATA_CAPS, &mut caps)
                    && caps.TemperatureWarning > 0)
                    .then(|| caps.TemperatureWarning as f32 / 10.0);
            }
        }
        let mut segments: D3DKMT_SEGMENTSIZEINFO = unsafe { zeroed() };
        if query(adapter.hAdapter, KMTQAITYPE_GETSEGMENTSIZE, &mut segments) && segments.DedicatedVideoMemorySize > 0 {
            let size = segments.DedicatedVideoMemorySize;
            sensors.vram_total = Some(sensors.vram_total.map_or(size, |biggest| biggest.max(size)));
        }
        unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: adapter.hAdapter }) };
    }
    sensors
}

/// Asks the graphics driver for one kind of adapter information.
fn query<T>(adapter: u32, kind: KMTQUERYADAPTERINFOTYPE, out: &mut T) -> bool {
    let mut request = D3DKMT_QUERYADAPTERINFO {
        hAdapter: adapter,
        Type: kind,
        pPrivateDriverData: out as *mut T as *mut core::ffi::c_void,
        PrivateDriverDataSize: size_of::<T>() as u32,
    };
    unsafe { D3DKMTQueryAdapterInfo(&mut request) == 0 }
}

/// Free and total space on the Windows drive.
pub fn disk_space() -> (Option<u64>, Option<u64>) {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let path = wide(&format!("{drive}\\"));
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, &mut total_free) } == 0 {
        return (None, None);
    }
    (Some(free), Some(total))
}

/// `None` on desktops (no battery).
pub fn battery() -> Option<Battery> {
    let mut status: SYSTEM_POWER_STATUS = unsafe { zeroed() };
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return None;
    }
    // 128: no battery; 255: unknown.
    if status.BatteryFlag & 128 != 0 || status.BatteryFlag == 255 || status.BatteryLifePercent > 100 {
        return None;
    }
    Some(Battery {
        percent: status.BatteryLifePercent,
        charging: status.ACLineStatus == 1,
        // u32::MAX: unknown, or plugged in.
        minutes_left: (status.ACLineStatus != 1 && status.BatteryLifeTime != u32::MAX)
            .then_some(status.BatteryLifeTime / 60),
    })
}

pub fn uptime_secs() -> u64 {
    (unsafe { GetTickCount64() }) / 1000
}
