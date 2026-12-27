//! Shared types. Every module talks through these; nobody else may redefine them.
//! `None` always means "macOS did not give us this", never zero.
use std::{collections::VecDeque, path::PathBuf, sync::Arc, time::Instant};

/// Where a process' numbers come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Read directly with proc_pid_rusage, every sample.
    Direct,
    /// Owned by another user: CPU from `ps` (about every 10 s), memory from `top` (about every 60 s). No energy.
    SystemTool,
}

#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    /// Executable name, not truncated where a path is readable. pid 0 is "kernel_task".
    pub name: String,
    pub path: Option<PathBuf>,
    pub source: Source,
    /// 100.0 = one core fully busy, as in Activity Monitor. None until two readings exist.
    pub cpu_percent: Option<f64>,
    /// Physical footprint in bytes (Activity Monitor's "Memory").
    pub mem_bytes: Option<u64>,
    /// Measured by macOS' per-process CPU energy counter (ri_energy_nj). Excludes screen, GPU, radios.
    pub cpu_energy_mw: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Group {
    /// Stable between samples: bundle path, or "exe:<path or name>" for non-app processes.
    pub key: String,
    pub name: String,
    /// Outermost .app bundle. UI loads the icon from it.
    pub bundle_path: Option<PathBuf>,
    pub bundle_id: Option<String>,
    /// Pid of the app's own main process, when it is one of `procs`.
    pub main_pid: Option<i32>,
    pub procs: Vec<Proc>,
    /// Sums of the known values; None if no member has a value.
    pub cpu_percent: Option<f64>,
    pub mem_bytes: Option<u64>,
    pub cpu_energy_mw: Option<f64>,
    /// True when at least one member lacks energy, so the energy sum is partial.
    pub energy_partial: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Metric { Cpu, Memory, Energy }

impl Group {
    pub fn value(&self, m: Metric) -> Option<f64> {
        match m { Metric::Cpu => self.cpu_percent, Metric::Memory => self.mem_bytes.map(|b| b as f64), Metric::Energy => self.cpu_energy_mw }
    }
}
impl Proc {
    pub fn value(&self, m: Metric) -> Option<f64> {
        match m { Metric::Cpu => self.cpu_percent, Metric::Memory => self.mem_bytes.map(|b| b as f64), Metric::Energy => self.cpu_energy_mw }
    }
}

/// Whole-machine CPU: 0..=100 across all cores together.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuTotal { pub user: f64, pub system: f64, pub cores: u32 }
impl CpuTotal { pub fn busy(&self) -> f64 { self.user + self.system } }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Pressure { #[default] Normal, Warning, Critical }

#[derive(Clone, Copy, Debug, Default)]
pub struct Memory {
    pub total: u64,
    /// app + wired + compressed, as Activity Monitor counts "Memory Used".
    pub used: u64,
    pub app: u64,
    pub wired: u64,
    pub compressed: u64,
    pub cached: u64,
    pub free: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub pressure: Pressure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChargeState { OnBattery, Charging, PluggedNotCharging, Full }

/// Time until a chosen percent. Always an estimate made by this app.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimeToTarget {
    Estimate { minutes: u32 },
    Charging,
    OnAcPower,
    AlreadyAtOrBelow,
    /// On battery, still collecting discharge readings.
    Gathering,
    /// Battery data missing or draw is effectively zero.
    Unavailable,
}

/// Present only while external power is connected.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Charger {
    /// What the charger says it can deliver. A rating, not a live reading.
    pub rated_watts: Option<u32>,
    /// Live power entering the Mac from the charger. Runs the Mac and charges the battery.
    pub input_watts: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Battery {
    /// The percent macOS itself shows.
    pub percent: u8,
    pub state: ChargeState,
    pub charger: Option<Charger>,
    /// Battery's own sensors, volts x amps. Positive = leaving the battery, negative = charging it.
    pub battery_watts: Option<f64>,
    /// Whole-Mac draw from the power telemetry, if reported.
    pub system_watts: Option<f64>,
    /// macOS' own estimate to empty (on battery) or to full (charging), minutes.
    pub os_minutes: Option<u32>,
    pub target_percent: u8,
    pub time_to_target: TimeToTarget,
    pub cycles: Option<u32>,
    /// Current full capacity / design capacity, 0..=100.
    pub health_percent: Option<f64>,
    pub temperature_c: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub struct HistPoint {
    pub at: Instant,
    pub cpu_busy: f64,
    pub mem_used: u64,
    pub mem_compressed: u64,
    pub pressure: Pressure,
    pub watts: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub at: Instant,
    pub cpu: CpuTotal,
    pub memory: Memory,
    /// None on a Mac without a battery.
    pub battery: Option<Battery>,
    /// Hottest spot on the chip. None if the Mac does not tell.
    pub chip_celsius: Option<f64>,
    /// Unsorted. The UI sorts.
    pub groups: Vec<Group>,
    pub history: Arc<VecDeque<HistPoint>>,
}
pub const HISTORY_SECONDS: u64 = 300;
