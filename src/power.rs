//! Battery readings, and our own estimate of the time until a chosen percent.
use crate::model::{Battery, ChargeState, Charger, TimeToTarget};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_io_kit::{
    IOObjectRelease, IOPSCopyExternalPowerAdapterDetails, IOPSCopyPowerSourcesInfo, IOPSCopyPowerSourcesList, IOPSGetPowerSourceDescription,
    IORegistryEntryCreateCFProperty, IOServiceGetMatchingService, IOServiceMatching, io_service_t, kIOMainPortDefault,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Time constant of the discharge average.
const SMOOTHING_SECS: f64 = 300.0;
/// Discharge time that must be covered before an estimate is given. Sensors update every 60 s,
/// so this is normally met by the second update seen.
const MIN_COVERED_SECS: f64 = 45.0;
/// Sensor updates further apart than this say nothing about the recent rate.
const MAX_GAP_SECS: f64 = 300.0;
/// Wall clock running ahead of `Instant` by this much means the Mac slept.
const SLEEP_SECS: f64 = 10.0;
/// Below this the draw is effectively zero.
const MIN_DISCHARGE_MA: f64 = 20.0;
const MAX_MINUTES: f64 = 48.0 * 60.0;
/// While plugged in, a battery losing more than this is draining, whatever the charging flag says.
const DRAINING_WATTS: f64 = 0.5;

/// One look at the battery, already decoded.
#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub state: ChargeState,
    pub percent: u8,
    /// When the sensors last refreshed, epoch seconds. Identifies distinct readings.
    pub updated: Option<i64>,
    /// Positive = leaving the battery.
    pub discharge_ma: Option<f64>,
    pub millivolts: Option<f64>,
    /// Running sum of system load samples (mW), and how many samples it holds.
    pub load_total: Option<(i64, i64)>,
    pub raw_mah: Option<f64>,
    pub raw_max_mah: Option<f64>,
}

/// Smooths the discharge rate and turns it into minutes. No IO: time and readings are passed in.
#[derive(Debug, Default)]
pub struct DischargeEstimator {
    last_seen: Option<(Instant, f64, bool)>,
    last_updated: Option<i64>,
    /// Start of the interval that the next sensor update will close.
    anchor: Option<Reading>,
    weighted_ma: f64,
    weight: f64,
    covered_secs: f64,
}

impl DischargeEstimator {
    pub fn new() -> Self { Self::default() }

    /// `last_updated` survives, so a reading taken before the unplug or sleep is not used again.
    fn reset(&mut self) {
        self.anchor = None;
        self.weighted_ma = 0.0;
        self.weight = 0.0;
        self.covered_secs = 0.0;
    }

    /// Call on every sample. `wall_secs` is epoch time: `Instant` stands still while a Mac sleeps.
    pub fn observe(&mut self, at: Instant, wall_secs: f64, r: &Reading) {
        let on_battery = r.state == ChargeState::OnBattery;
        if let Some((prev_at, prev_wall, prev_on_battery)) = self.last_seen {
            let awake = at.saturating_duration_since(prev_at).as_secs_f64();
            if (wall_secs - prev_wall - awake).abs() > SLEEP_SECS || prev_on_battery != on_battery {
                self.reset();
            }
        }
        self.last_seen = Some((at, wall_secs, on_battery));

        if r.updated.is_none() || r.updated == self.last_updated { return; }
        self.last_updated = r.updated;
        if !on_battery { return; }

        if let Some(from) = self.anchor {
            let secs = (r.updated.unwrap_or(0) - from.updated.unwrap_or(0)) as f64;
            if secs <= 0.0 || secs > MAX_GAP_SECS {
                self.reset();
            } else if let Some(ma) = mean_discharge(&from, r, secs) {
                let keep = (-secs / SMOOTHING_SECS).exp();
                self.weighted_ma = self.weighted_ma * keep + ma * (1.0 - keep);
                self.weight = self.weight * keep + (1.0 - keep);
                self.covered_secs += secs;
            }
        }
        self.anchor = Some(*r);
    }

    pub fn time_to(&self, r: &Reading, target_percent: u8) -> TimeToTarget {
        match r.state {
            ChargeState::Charging => return TimeToTarget::Charging,
            ChargeState::PluggedNotCharging | ChargeState::Full => return TimeToTarget::OnAcPower,
            ChargeState::OnBattery => {}
        }
        if r.percent <= target_percent { return TimeToTarget::AlreadyAtOrBelow; }
        let Some(max_mah) = r.raw_max_mah.filter(|m| *m > 0.0) else { return TimeToTarget::Unavailable };
        if r.updated.is_none() || (r.discharge_ma.is_none() && r.load_total.is_none()) {
            return TimeToTarget::Unavailable;
        }
        if self.covered_secs < MIN_COVERED_SECS { return TimeToTarget::Gathering; }
        let rate = self.weighted_ma / self.weight;
        if !rate.is_finite() || rate < MIN_DISCHARGE_MA { return TimeToTarget::Unavailable; }
        let minutes = mah_until(r, max_mah, target_percent) / rate * 60.0;
        if minutes > MAX_MINUTES { return TimeToTarget::Unavailable; }
        TimeToTarget::Estimate { minutes: round_minutes(minutes) }
    }
}

/// macOS shows 100% at about 95% of the raw capacity (raw 67.19% shows as 71, 66.93% as 70), rounded.
/// So one shown percent is 0.95% of raw, and "5%" appears at 5.5. The raw charge only places us
/// inside the shown percent, so the result is zero exactly when the shown number becomes the target.
fn mah_until(r: &Reading, max_mah: f64, target_percent: u8) -> f64 {
    let mah_per_percent = max_mah * 0.95 / 100.0;
    let shown = f64::from(r.percent);
    let exact = r.raw_mah.map_or(shown, |raw| (raw / mah_per_percent).clamp(shown - 0.5, shown + 0.5));
    (exact - f64::from(target_percent) - 0.5).max(0.0) * mah_per_percent
}

/// Mean current between two sensor updates. The load counter holds about one sample per second, so
/// it sees what happened in between; the two instant readings alone can be off by half.
fn mean_discharge(from: &Reading, to: &Reading, secs: f64) -> Option<f64> {
    if let (Some((sum0, n0)), Some((sum1, n1)), Some(mv)) = (from.load_total, to.load_total, to.millivolts) {
        let (sum, n) = (sum1.wrapping_sub(sum0) as f64, n1.wrapping_sub(n0) as f64);
        if n > 0.0 && n <= secs * 2.0 + 5.0 && sum > 0.0 && sum / n < 200_000.0 && mv > 0.0 {
            return Some(sum / n / mv * 1000.0);
        }
    }
    Some(((from.discharge_ma? + to.discharge_ma?) / 2.0).max(0.0))
}

fn round_minutes(m: f64) -> u32 {
    let step = if m >= 300.0 { 10.0 } else if m >= 60.0 { 5.0 } else { 1.0 };
    ((m / step).round() * step).max(1.0) as u32
}

/// Currents are signed, but some gauges publish them as unsigned 16 or 32 bit two's complement.
/// Real currents stay far below 32 A, so the ranges cannot collide.
fn signed_ma(v: i64) -> i64 {
    match v {
        0x8000..=0xFFFF => v - 0x1_0000,
        0x8000_0000..=0xFFFF_FFFF => v - 0x1_0000_0000,
        _ => v,
    }
}

fn number(v: CFRetained<CFType>) -> Option<i64> { v.downcast::<CFNumber>().ok()?.as_i64() }

fn entry(d: &CFDictionary, key: &'static str) -> Option<CFRetained<CFType>> {
    // SAFETY: IOKit's property and power source dictionaries have CFString keys and CF object values.
    unsafe { d.cast_unchecked::<CFString, CFType>() }.get(&CFString::from_static_str(key))
}

/// Everything needed to say where the power is going, before any judgement.
#[derive(Clone, Copy, Default)]
struct PowerFacts {
    external: bool,
    charging: bool,
    full: bool,
    /// False when the sensor readings were taken before the last plug, unplug or charging change.
    fresh: bool,
    /// Positive = leaving the battery.
    battery_watts: Option<f64>,
    rated_watts: Option<i64>,
    input_mw: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PowerFlow { state: ChargeState, charger: Option<Charger>, battery_watts: Option<f64> }

fn power_flow(f: PowerFacts) -> PowerFlow {
    let battery_watts = f.battery_watts.filter(|w| f.fresh && w.abs() < 200.0);
    if !f.external {
        return PowerFlow { state: ChargeState::OnBattery, charger: None, battery_watts };
    }
    let state = if battery_watts.is_some_and(|w| w > DRAINING_WATTS) {
        ChargeState::PluggedNotCharging
    } else if f.charging {
        ChargeState::Charging
    } else if f.full {
        ChargeState::Full
    } else {
        ChargeState::PluggedNotCharging
    };
    let charger = Charger {
        rated_watts: f.rated_watts.filter(|w| (1..=500).contains(w)).map(|w| w as u32),
        input_watts: f.input_mw.filter(|mw| f.fresh && (100..=250_000).contains(mw)).map(|mw| mw as f64 / 1000.0),
    };
    // Charging at zero or less means the current has not been measured yet.
    let battery_watts = battery_watts.filter(|w| state != ChargeState::Charging || *w < 0.0);
    PowerFlow { state, charger: Some(charger), battery_watts }
}

/// At launch, a discharge reading while plugged in may be from just before the plug went in. Wait for the next one.
fn may_predate_plug(external: bool, milliamps: Option<f64>) -> bool { external && milliamps.is_some_and(|a| a < 0.0) }

fn adapter_rating() -> Option<i64> { number(entry(&*IOPSCopyExternalPowerAdapterDetails()?, "Watts")?) }

struct Service(io_service_t);

impl Service {
    fn find() -> Option<Self> {
        // SAFETY: valid C string; the matching call consumes the one reference passed to it.
        let service = unsafe {
            let matching = IOServiceMatching(c"AppleSmartBattery".as_ptr())?;
            let matching: CFRetained<CFDictionary> = (&*matching).into();
            IOServiceGetMatchingService(kIOMainPortDefault, Some(matching))
        };
        (service != 0).then_some(Self(service))
    }

    fn get(&self, key: &'static str) -> Option<CFRetained<CFType>> {
        // SAFETY: the handle is owned by self and still retained.
        unsafe { IORegistryEntryCreateCFProperty(self.0, Some(&CFString::from_static_str(key)), None, 0) }
    }
    fn int(&self, key: &'static str) -> Option<i64> { number(self.get(key)?) }
    fn flag(&self, key: &'static str) -> Option<bool> { Some(self.get(key)?.downcast::<CFBoolean>().ok()?.as_bool()) }
}

impl Drop for Service {
    fn drop(&mut self) { IOObjectRelease(self.0); }
}

/// What the menu bar and `pmset` show. The registry's own TimeRemaining disagrees with both.
#[derive(Clone, Copy, Default)]
struct Shown { percent: Option<u8>, to_empty: Option<u32>, to_full: Option<u32> }

fn shown_by_macos() -> Shown { read_power_sources().unwrap_or_default() }

fn read_power_sources() -> Option<Shown> {
    let info = IOPSCopyPowerSourcesInfo()?;
    // SAFETY: `info` and the list entries come straight from the calls that define them.
    let list: CFRetained<CFArray> = unsafe { IOPSCopyPowerSourcesList(Some(&info)) }?;
    let list = unsafe { list.cast_unchecked::<CFType>() };
    let internal = CFString::from_static_str("InternalBattery");
    for i in 0..list.len() {
        let Some(source) = list.get(i) else { continue };
        let Some(d) = (unsafe { IOPSGetPowerSourceDescription(Some(&info), Some(&source)) }) else { continue };
        let kind = entry(&d, "Type").and_then(|t| t.downcast::<CFString>().ok());
        if kind.is_none_or(|k| *k != *internal) { continue; }
        let int = |key| entry(&d, key).and_then(number);
        // -1 means macOS is still working it out; 0 fills whichever field does not apply.
        let minutes = |key| int(key).filter(|m| (1..65535).contains(m)).map(|m| m as u32);
        let percent = match (int("Current Capacity"), int("Max Capacity")) {
            (Some(now), Some(max)) if now >= 0 && max > 0 =>
                Some((now as f64 * 100.0 / max as f64).round().min(100.0) as u8),
            _ => None,
        };
        return Some(Shown { percent, to_empty: minutes("Time to Empty"), to_full: minutes("Time to Full Charge") });
    }
    None
}

/// The slow part of the registry entry, re-read only when the sensors have refreshed.
#[derive(Clone, Copy, Default)]
struct Sensors {
    installed: bool,
    percent: Option<u8>,
    full: bool,
    millivolts: Option<f64>,
    /// As published: negative = discharging.
    milliamps: Option<f64>,
    system_mw: Option<f64>,
    input_mw: Option<i64>,
    load_total: Option<(i64, i64)>,
    raw_mah: Option<f64>,
    raw_max_mah: Option<f64>,
    cycles: Option<u32>,
    health_percent: Option<f64>,
}

impl Sensors {
    fn read(s: &Service) -> Self {
        let mah = |key| s.int(key).filter(|v| (0..100_000).contains(v)).map(|v| v as f64);
        let telemetry = s.get("PowerTelemetryData").and_then(|t| t.downcast::<CFDictionary>().ok());
        let load = |key| telemetry.as_ref().and_then(|t| entry(t, key)).and_then(number);
        let raw_max_mah = mah("AppleRawMaxCapacity").filter(|v| *v > 0.0);
        // Nominal is what the Maximum Capacity in System Settings follows; raw max reads about 3% lower.
        let full_mah = mah("NominalChargeCapacity").filter(|v| *v > 0.0).or(raw_max_mah);
        Self {
            installed: s.flag("BatteryInstalled").unwrap_or(true),
            percent: s.int("CurrentCapacity").filter(|p| (0..=100).contains(p)).map(|p| p as u8),
            full: s.flag("FullyCharged").unwrap_or(false),
            millivolts: s.int("Voltage").filter(|v| (1_000..30_000).contains(v)).map(|v| v as f64),
            milliamps: s.int("InstantAmperage").or_else(|| s.int("Amperage")).map(signed_ma)
                .filter(|a| (-30_000..30_000).contains(a)).map(|a| a as f64),
            system_mw: load("SystemLoad").filter(|w| (1..200_000).contains(w)).map(|w| w as f64),
            input_mw: load("SystemPowerIn"),
            load_total: load("AccumulatedSystemLoad").zip(load("SystemLoadAccumulatorCount")),
            raw_mah: mah("AppleRawCurrentCapacity"),
            raw_max_mah,
            cycles: s.int("CycleCount").and_then(|c| u32::try_from(c).ok()),
            health_percent: full_mah.zip(mah("DesignCapacity").filter(|v| *v > 0.0))
                .map(|(now, design)| (now / design * 100.0).min(100.0)),
        }
    }
}

/// The three small properties looked at on every sample.
#[derive(Clone, Copy, PartialEq)]
struct Pulse { external: bool, charging: bool, updated: Option<i64> }

impl Pulse {
    fn read(s: &Service) -> Option<Self> {
        Some(Self {
            external: s.flag("ExternalConnected")?,
            charging: s.flag("IsCharging").unwrap_or(false),
            updated: s.int("UpdateTime").filter(|t| *t > 0),
        })
    }
}

/// How often to look for the battery again when it is missing or its sensors have stopped moving.
const REMATCH_EVERY: Duration = Duration::from_secs(60);
const SENSORS_STUCK_SECS: f64 = 600.0;

pub struct PowerSampler {
    service: Option<Service>,
    matched_at: Option<Instant>,
    pulse: Option<Pulse>,
    sensors: Sensors,
    sensors_at: Option<Instant>,
    /// Update time of a current measured before the charger was plugged or unplugged.
    outdated_current: Option<i64>,
    estimator: DischargeEstimator,
}

impl Default for PowerSampler { fn default() -> Self { Self::new() } }

impl PowerSampler {
    pub fn new() -> Self {
        Self {
            service: None, matched_at: None, pulse: None, sensors: Sensors::default(), sensors_at: None,
            outdated_current: None, estimator: DischargeEstimator::new(),
        }
    }

    pub fn sample(&mut self, at: Instant, target_percent: u8) -> Option<Battery> {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let pulse = self.read_pulse(at, wall)?;

        let expired = self.sensors_at.is_none_or(|t| at.saturating_duration_since(t) >= REMATCH_EVERY);
        if self.pulse != Some(pulse) || expired {
            self.sensors = Sensors::read(self.service.as_ref()?);
            self.sensors_at = Some(at);
            if let Some(old) = self.pulse {
                if old.updated != pulse.updated {
                    self.outdated_current = None;
                } else if old.external != pulse.external || old.charging != pulse.charging {
                    self.outdated_current = pulse.updated;
                }
            } else if may_predate_plug(pulse.external, self.sensors.milliamps) {
                self.outdated_current = pulse.updated;
            }
            self.pulse = Some(pulse);
        }
        let s = self.sensors;
        if !s.installed { return None; }

        let shown = shown_by_macos();
        let percent = shown.percent.or(s.percent)?;
        let discharge_ma = s.milliamps.map(|a| 0.0 - a);
        let flow = power_flow(PowerFacts {
            external: pulse.external,
            charging: pulse.charging,
            full: s.full || percent >= 100,
            fresh: self.outdated_current.is_none() || self.outdated_current != pulse.updated,
            battery_watts: s.millivolts.zip(discharge_ma).map(|(mv, ma)| mv * ma / 1e6),
            // Asked for live: a new charger takes a moment to report its rating.
            rated_watts: if pulse.external { adapter_rating() } else { None },
            input_mw: s.input_mw,
        });
        let state = flow.state;
        let reading = Reading {
            state, percent, updated: pulse.updated, discharge_ma, millivolts: s.millivolts,
            load_total: s.load_total, raw_mah: s.raw_mah, raw_max_mah: s.raw_max_mah,
        };
        self.estimator.observe(at, wall, &reading);

        Some(Battery {
            percent,
            state,
            charger: flow.charger,
            battery_watts: flow.battery_watts,
            system_watts: s.system_mw.map(|mw| mw / 1000.0),
            os_minutes: match state {
                ChargeState::OnBattery => shown.to_empty,
                ChargeState::Charging => shown.to_full,
                _ => None,
            },
            target_percent,
            time_to_target: self.estimator.time_to(&reading, target_percent),
            cycles: s.cycles,
            health_percent: s.health_percent,
            // The registry has a Temperature, but Apple documents no unit for it. The engine asks the sensors.
            temperature_c: None,
        })
    }

    fn read_pulse(&mut self, at: Instant, wall: f64) -> Option<Pulse> {
        let pulse = self.service.as_ref().and_then(Pulse::read);
        let stuck = pulse.is_none_or(|p| p.updated.is_some_and(|u| wall - u as f64 > SENSORS_STUCK_SECS));
        let may_match = self.matched_at.is_none_or(|t| at.saturating_duration_since(t) >= REMATCH_EVERY);
        if !stuck || !may_match { return pulse; }
        self.matched_at = Some(at);
        self.service = Service::find();
        self.service.as_ref().and_then(Pulse::read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_right_after_plugging_in_does_not_claim_a_drain() {
        assert!(may_predate_plug(true, Some(-590.0)));
        assert!(!may_predate_plug(true, Some(1671.0)));
        assert!(!may_predate_plug(false, Some(-590.0)));
        assert!(!may_predate_plug(true, None));
    }

    /// 4000 mAh raw, so one shown percent is 38 mAh.
    fn reading(ma: f64) -> Reading {
        Reading {
            state: ChargeState::OnBattery, percent: 70, updated: None, discharge_ma: Some(ma),
            millivolts: Some(12_000.0), load_total: None, raw_mah: Some(2660.0), raw_max_mah: Some(4000.0),
        }
    }

    struct Sim { est: DischargeEstimator, start: Instant, awake: u64, wall: i64, last: Reading }

    impl Sim {
        fn new() -> Self {
            Self { est: DischargeEstimator::new(), start: Instant::now(), awake: 0, wall: 1_800_000_000, last: reading(0.0) }
        }
        /// Time passes and the sensors refresh.
        fn step(&mut self, secs: u64, r: Reading) {
            self.awake += secs;
            self.wall += secs as i64;
            self.see(Reading { updated: Some(self.wall), ..r });
        }
        fn see(&mut self, r: Reading) {
            self.last = r;
            self.est.observe(self.start + Duration::from_secs(self.awake), self.wall as f64, &r);
        }
        fn drain(&mut self, updates: usize, ma: f64) { for _ in 0..updates { self.step(60, reading(ma)); } }
        fn to(&self, target: u8) -> TimeToTarget { self.est.time_to(&self.last, target) }
        fn minutes(&self, target: u8) -> u32 {
            match self.to(target) { TimeToTarget::Estimate { minutes } => minutes, other => panic!("{other:?}") }
        }
    }

    #[test]
    fn steady_drain() {
        let mut s = Sim::new();
        s.drain(1, 500.0);
        assert_eq!(s.to(5), TimeToTarget::Gathering);
        s.drain(1, 500.0);
        assert_eq!(s.minutes(5), 295); // 64.5 percent x 38 mAh / 500 mA = 294.1 min
        s.drain(20, 500.0);
        assert_eq!(s.minutes(5), 295);
    }

    #[test]
    fn repeated_reading_is_not_new_data() {
        let mut s = Sim::new();
        s.drain(1, 500.0);
        for _ in 0..60 {
            s.awake += 2;
            s.wall += 2;
            s.see(s.last);
        }
        assert_eq!(s.to(5), TimeToTarget::Gathering);
    }

    #[test]
    fn spike_is_smoothed_and_forgotten() {
        let mut s = Sim::new();
        s.drain(11, 500.0);
        s.drain(1, 1500.0);
        s.drain(1, 500.0);
        let during = s.minutes(5); // 1500 mA alone would say 98
        assert!((200..290).contains(&during), "{during}");
        s.drain(25, 500.0);
        assert!(s.minutes(5) >= 285);
    }

    #[test]
    fn load_counter_beats_two_instant_readings() {
        let mut s = Sim::new();
        s.step(60, Reading { load_total: Some((1_000_000, 100)), ..reading(500.0) });
        s.step(60, Reading { load_total: Some((1_000_000 + 57 * 6_000, 157)), ..reading(3000.0) });
        assert_eq!(s.minutes(5), 295); // 6 W at 12 V = 500 mA
    }

    #[test]
    fn broken_load_counter_falls_back_to_current() {
        let mut s = Sim::new();
        s.step(60, Reading { load_total: Some((1_000_000, 100)), ..reading(500.0) });
        s.step(60, Reading { load_total: Some((50, 1)), ..reading(500.0) });
        assert_eq!(s.minutes(5), 295);
    }

    #[test]
    fn plugged_in_states() {
        let mut s = Sim::new();
        s.drain(5, 500.0);
        for (state, want) in [
            (ChargeState::Charging, TimeToTarget::Charging),
            (ChargeState::PluggedNotCharging, TimeToTarget::OnAcPower),
            (ChargeState::Full, TimeToTarget::OnAcPower),
        ] {
            s.step(60, Reading { state, ..reading(-1000.0) });
            assert_eq!(s.to(5), want);
        }
    }

    #[test]
    fn at_or_below_target() {
        let mut s = Sim::new();
        s.drain(3, 500.0);
        assert_eq!(s.to(70), TimeToTarget::AlreadyAtOrBelow);
        assert_eq!(s.to(80), TimeToTarget::AlreadyAtOrBelow);
    }

    #[test]
    fn reaches_zero_with_the_shown_percent() {
        let at = |percent, raw| Reading { percent, raw_mah: Some(raw), ..reading(500.0) };
        assert!(mah_until(&at(6, 5.5 * 38.0), 4000.0, 5) < 0.001);
        assert!((mah_until(&at(6, 6.5 * 38.0), 4000.0, 5) - 38.0).abs() < 0.001);
        // Raw disagreeing with macOS never moves us outside the shown percent.
        assert!(mah_until(&at(6, 0.0), 4000.0, 5) < 0.001);
        assert!((mah_until(&at(6, 4000.0), 4000.0, 5) - 38.0).abs() < 0.001);
    }

    #[test]
    fn missing_readings() {
        let mut s = Sim::new();
        s.step(60, Reading { discharge_ma: None, ..reading(0.0) });
        assert_eq!(s.to(5), TimeToTarget::Unavailable);
        s.see(Reading { updated: None, ..reading(500.0) });
        assert_eq!(s.to(5), TimeToTarget::Unavailable);
        s.drain(3, 500.0);
        s.last.raw_max_mah = None;
        assert_eq!(s.to(5), TimeToTarget::Unavailable);
    }

    #[test]
    fn zero_or_tiny_current() {
        for ma in [0.0, 25.0] {
            let mut s = Sim::new();
            s.drain(5, ma);
            assert_eq!(s.to(5), TimeToTarget::Unavailable);
        }
    }

    #[test]
    fn unplugging_starts_over() {
        let mut s = Sim::new();
        s.drain(10, 2000.0);
        s.step(60, Reading { state: ChargeState::Charging, ..reading(-1500.0) });
        // Unplugged, but the sensors still hold the reading made while charging.
        s.awake += 2;
        s.wall += 2;
        s.see(Reading { state: ChargeState::OnBattery, ..s.last });
        assert_eq!(s.to(5), TimeToTarget::Gathering);
        s.drain(1, 500.0);
        assert_eq!(s.to(5), TimeToTarget::Gathering);
        s.drain(1, 500.0);
        assert_eq!(s.minutes(5), 295);
    }

    #[test]
    fn sleep_starts_over() {
        let mut s = Sim::new();
        s.drain(10, 2000.0);
        s.wall += 120; // the wall clock moved, `Instant` did not
        s.drain(1, 500.0);
        assert_eq!(s.to(5), TimeToTarget::Gathering);
        s.drain(1, 500.0);
        assert_eq!(s.minutes(5), 295);
    }

    #[test]
    fn long_gap_starts_over() {
        let mut s = Sim::new();
        s.drain(10, 2000.0);
        s.step(900, reading(500.0));
        assert_eq!(s.to(5), TimeToTarget::Gathering);
        s.drain(1, 500.0);
        assert_eq!(s.minutes(5), 295);
    }

    #[test]
    fn target_is_adjustable_and_five_percent_comes_before_empty() {
        let mut s = Sim::new();
        s.drain(3, 500.0);
        assert_eq!(s.minutes(20), 225);
        assert_eq!(s.minutes(5), 295);
        assert_eq!(s.minutes(0), 320);
    }

    #[test]
    fn minutes_are_rounded() {
        assert_eq!([0.0, 0.4, 41.6, 59.7, 62.4, 294.1, 316.9].map(round_minutes), [1, 1, 42, 60, 60, 295, 320]);
    }

    #[test]
    fn twos_complement() {
        assert_eq!(signed_ma(18_446_744_073_709_551_059_u64 as i64), -557);
        assert_eq!(signed_ma(0xFFFF_FDD3), -557);
        assert_eq!(signed_ma(0xFDD3), -557);
        assert_eq!(signed_ma(1500), 1500);
        assert_eq!(signed_ma(0), 0);
    }

    /// Plugged in with a 30 W charger, 20 W coming in, 12 W going into the battery.
    fn charging() -> PowerFacts {
        PowerFacts {
            external: true, charging: true, full: false, fresh: true, battery_watts: Some(-12.0),
            rated_watts: Some(30), input_mw: Some(20_000),
        }
    }
    const CHARGER: Charger = Charger { rated_watts: Some(30), input_watts: Some(20.0) };

    #[test]
    fn flow_while_charging() {
        assert_eq!(power_flow(charging()),
            PowerFlow { state: ChargeState::Charging, charger: Some(CHARGER), battery_watts: Some(-12.0) });
        // Flag is set but no current has been measured: no misleading 0 W.
        let f = power_flow(PowerFacts { battery_watts: Some(0.0), ..charging() });
        assert_eq!((f.state, f.battery_watts), (ChargeState::Charging, None));
    }

    #[test]
    fn flow_when_full_or_on_hold() {
        let idle = PowerFacts { charging: false, battery_watts: Some(0.0), ..charging() };
        for (full, state) in [(true, ChargeState::Full), (false, ChargeState::PluggedNotCharging)] {
            assert_eq!(power_flow(PowerFacts { full, ..idle }),
                PowerFlow { state, charger: Some(CHARGER), battery_watts: Some(0.0) });
        }
    }

    #[test]
    fn flow_when_draining_while_plugged_in() {
        for charging_flag in [true, false] {
            let f = power_flow(PowerFacts { charging: charging_flag, battery_watts: Some(4.0), ..charging() });
            assert_eq!(f, PowerFlow {
                state: ChargeState::PluggedNotCharging, charger: Some(CHARGER), battery_watts: Some(4.0),
            });
        }
    }

    #[test]
    fn flow_when_unplugged() {
        // Leftover adapter readings must not show up.
        let f = power_flow(PowerFacts { external: false, charging: false, battery_watts: Some(5.0), ..charging() });
        assert_eq!(f, PowerFlow { state: ChargeState::OnBattery, charger: None, battery_watts: Some(5.0) });
    }

    #[test]
    fn flow_with_unusable_charger_readings() {
        for rated in [None, Some(0), Some(-1), Some(90_000)] {
            let c = power_flow(PowerFacts { rated_watts: rated, ..charging() }).charger.unwrap();
            assert_eq!(c, Charger { rated_watts: None, ..CHARGER });
        }
        for input in [None, Some(0), Some(-5), Some(9_000_000)] {
            let c = power_flow(PowerFacts { input_mw: input, ..charging() }).charger.unwrap();
            assert_eq!(c, Charger { input_watts: None, ..CHARGER });
        }
    }

    #[test]
    fn flow_right_after_plugging_in() {
        // The sensors still hold the drain from before; only the rating is current.
        let f = power_flow(PowerFacts { fresh: false, battery_watts: Some(5.0), ..charging() });
        assert_eq!(f, PowerFlow {
            state: ChargeState::Charging, charger: Some(Charger { input_watts: None, ..CHARGER }), battery_watts: None,
        });
    }
}
