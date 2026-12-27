//! Background sampling thread. Slows right down when the window cannot be seen.
use crate::{model::*, power::PowerSampler, procs::ProcSampler, system::SystemSampler, temps::Thermometer};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

pub const VISIBLE_EVERY: Duration = Duration::from_secs(2);
pub const HIDDEN_EVERY: Duration = Duration::from_secs(30);

/// Pause between a baseline and the reading that is shown.
const BASELINE_GAP: Duration = Duration::from_millis(700);

struct Control { visible: bool, target: u8, wake: bool }

#[derive(Clone)]
pub struct Engine { shared: Arc<(Mutex<Control>, Condvar)> }

/// Holds all samplers. `--dump` uses it directly, without a thread.
pub struct Sampler {
    sys: SystemSampler,
    thermometer: Option<Thermometer>,
    procs: ProcSampler,
    power: PowerSampler,
    history: VecDeque<HistPoint>,
}

impl Default for Sampler { fn default() -> Self { Self::new() } }

impl Sampler {
    pub fn new() -> Self {
        Self { sys: SystemSampler::new(), thermometer: Thermometer::new(), procs: ProcSampler::new(), power: PowerSampler::new(), history: VecDeque::new() }
    }

    /// `with_procs` false skips the process walk; returned groups are then empty.
    pub fn sample(&mut self, target_percent: u8, with_procs: bool) -> Snapshot {
        // Plain threads have no pool, so anything a framework autoreleases would stay for good.
        objc2::rc::autoreleasepool(|_| self.read(target_percent, with_procs))
    }

    fn read(&mut self, target_percent: u8, with_procs: bool) -> Snapshot {
        let at = Instant::now();
        let cpu = self.sys.cpu();
        let memory = self.sys.memory();
        let battery = self.power.sample(at, target_percent);
        let groups = if with_procs { self.procs.sample(at) } else { Vec::new() };
        if let Some(c) = cpu {
            self.history.push_back(HistPoint {
                at, cpu_busy: c.busy(), mem_used: memory.used, mem_compressed: memory.compressed,
                pressure: memory.pressure,
                watts: battery.and_then(|b| b.system_watts.or(b.battery_watts.filter(|w| *w > 0.0))),
            });
        }
        while self.history.front().is_some_and(|p| at.duration_since(p.at).as_secs() > HISTORY_SECONDS) {
            self.history.pop_front();
        }
        // Nobody sees it while hidden.
        let thermometer = self.thermometer.as_ref().filter(|_| with_procs);
        let chip_celsius = thermometer.and_then(Thermometer::chip);
        let battery = battery.map(|b| Battery { temperature_c: thermometer.and_then(Thermometer::battery), ..b });
        Snapshot { at, cpu: cpu.unwrap_or_default(), memory, battery, chip_celsius, groups, history: Arc::new(self.history.clone()) }
    }
}

impl Engine {
    /// `deliver` runs on the sampling thread; hop to the main thread inside it.
    pub fn start(target_percent: u8, deliver: impl Fn(Snapshot) + Send + 'static) -> Self {
        let shared = Arc::new((Mutex::new(Control { visible: true, target: target_percent, wake: false }), Condvar::new()));
        let s = shared.clone();
        std::thread::Builder::new().name("sampler".into()).spawn(move || {
            let mut sampler = Sampler::new();
            sampler.sample(target_percent, true); // baseline: rates need two readings
            std::thread::sleep(BASELINE_GAP);
            let mut walked = Instant::now();
            loop {
                let (visible, target) = { let c = s.0.lock().unwrap(); (c.visible, c.target) };
                // Back after a while out of sight: without a new baseline the first numbers
                // would be averages over all that time.
                if visible && walked.elapsed() > VISIBLE_EVERY * 3 {
                    sampler.sample(target, true);
                    std::thread::sleep(BASELINE_GAP);
                }
                let snap = sampler.sample(target, visible);
                if visible { walked = Instant::now(); }
                if visible { deliver(snap); }
                let mut c = s.0.lock().unwrap();
                let until = Instant::now() + if c.visible { VISIBLE_EVERY } else { HIDDEN_EVERY };
                while !c.wake {
                    let now = Instant::now();
                    if now >= until { break; }
                    c = s.1.wait_timeout(c, until - now).unwrap().0;
                }
                c.wake = false;
            }
        }).expect("sampler thread");
        Self { shared }
    }

    pub fn set_visible(&self, visible: bool) {
        let mut c = self.shared.0.lock().unwrap();
        if c.visible != visible {
            c.visible = visible;
            c.wake = visible;
            self.shared.1.notify_one();
        }
    }

    pub fn set_target(&self, percent: u8) {
        let mut c = self.shared.0.lock().unwrap();
        c.target = percent;
        c.wake = true;
        self.shared.1.notify_one();
    }
}
