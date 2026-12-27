//! One file on purpose: every file in tests/ is linked separately, which costs memory.
use mac_monitor::{explain::*, model::*, safety::quit_check};
use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

const OWN: i32 = 999_999;
const GB: u64 = 1 << 30;

fn me() -> u32 { unsafe { libc::geteuid() } }

fn proc(pid: i32, uid: u32, name: &str) -> Proc {
    Proc { pid, ppid: 1, uid, name: name.into(), path: None, source: Source::Direct, cpu_percent: None, mem_bytes: None, cpu_energy_mw: None }
}
fn group(name: &str, bundle: Option<&str>) -> Group {
    Group {
        key: name.into(), name: name.into(), bundle_path: bundle.map(PathBuf::from), bundle_id: None, main_pid: Some(500),
        procs: vec![proc(500, me(), name)], cpu_percent: None, mem_bytes: None, cpu_energy_mw: None, energy_partial: false,
    }
}
fn helium(cpu: f64, mem: u64) -> Group {
    let mut g = group("Helium", Some("/Applications/Helium.app"));
    g.bundle_id = Some("net.imput.helium".into());
    (g.cpu_percent, g.mem_bytes) = (Some(cpu), Some(mem));
    g
}
/// `cpu` holds whole-Mac readings, oldest first, 2 s apart, the last one at the snapshot time.
fn snap(cpu: &[f64], groups: Vec<Group>) -> Snapshot {
    let start = Instant::now();
    let point = |i: usize, v: f64| HistPoint {
        at: start + Duration::from_secs(2 * i as u64), cpu_busy: v, mem_used: 5 * GB, mem_compressed: 0, pressure: Pressure::Normal, watts: None,
    };
    Snapshot {
        at: start + Duration::from_secs(2 * cpu.len().saturating_sub(1) as u64),
        cpu: CpuTotal { user: cpu.last().copied().unwrap_or(0.0), system: 0.0, cores: 8 },
        memory: Memory { total: 8 * GB, used: 5 * GB, swap_used: 3 * GB, swap_total: 4 * GB, ..Default::default() },
        battery: None, chip_celsius: None, groups,
        history: Arc::new(cpu.iter().enumerate().map(|(i, v)| point(i, *v)).collect()),
    }
}
fn battery(percent: u8, state: ChargeState) -> Battery {
    Battery {
        percent, state, charger: None, battery_watts: Some(5.0), system_watts: None, os_minutes: Some(35), target_percent: 5,
        time_to_target: TimeToTarget::Gathering, cycles: None, health_percent: None, temperature_c: None,
    }
}

// ---- Headline ----

#[test]
fn memory_message_is_held_briefly_when_pressure_flickers() {
    let mut s = snap(&[10.0; 20], vec![helium(5.0, 2 * GB)]);
    let mut history = (*s.history).clone();
    let last = history.len() - 1;
    history[last - 3].pressure = Pressure::Warning;
    s.history = Arc::new(history.clone());
    assert_eq!(headline(&s).title, "Memory is tight.");
    history[last - 3].pressure = Pressure::Normal;
    history[0].pressure = Pressure::Warning; // long ago
    s.history = Arc::new(history);
    assert_ne!(headline(&s).title, "Memory is tight.");
}

#[test]
fn memory_pressure_comes_first_and_names_the_top_app() {
    let mut s = snap(&[95.0; 20], vec![helium(400.0, 2 * GB + GB / 10), group("Small", None)]);
    s.battery = Some(battery(4, ChargeState::OnBattery));
    s.memory.pressure = Pressure::Warning;
    let h = headline(&s);
    assert_eq!((h.title.as_str(), h.tone), ("Memory is tight.", Tone::Notice));
    assert!(h.detail.starts_with("Helium is using the most, 2.1 GB."), "{}", h.detail);
    s.memory.pressure = Pressure::Critical;
    assert_eq!(headline(&s).tone, Tone::Alert);
}

#[test]
fn never_suggests_quitting_system_processes() {
    let mut ws = group("WindowServer", None);
    (ws.cpu_percent, ws.mem_bytes) = (Some(150.0), Some(2 * GB));
    let mut s = snap(&[40.0; 20], vec![ws]);
    let hog = headline(&s);
    assert!(hog.title.starts_with("WindowServer"));
    s.memory.pressure = Pressure::Critical;
    for h in [hog, headline(&s)] {
        assert!(!h.detail.contains("quit") && !h.detail.contains("Closing"), "{}", h.detail);
    }
}

#[test]
fn swap_alone_is_calm() {
    let h = headline(&snap(&[10.0; 20], vec![helium(5.0, GB)]));
    assert_eq!(h.tone, Tone::Calm);
    assert_eq!(h.detail, "The processor averaged 10% busy, and 5.0 GB of 8.0 GB memory is in use.");
}

#[test]
fn busy_cpu_uses_the_average_and_keeps_the_two_scales_apart() {
    let h = headline(&snap(&[80.0; 20], vec![helium(230.0, GB)]));
    assert_eq!(h.title, "The processor is very busy.");
    assert_eq!(h.detail, "It averaged 80% busy over the last 30 seconds. Helium is using the most, about 2.3 of 8 cores.");
}

#[test]
fn one_spike_or_one_dip_does_not_change_the_message() {
    let mut spike = [10.0; 20];
    spike[19] = 100.0;
    assert_eq!(headline(&snap(&spike, vec![helium(700.0, GB)])).tone, Tone::Calm);
    let mut dip = [90.0; 20];
    dip[19] = 5.0;
    assert_eq!(headline(&snap(&dip, vec![helium(20.0, GB)])).title, "The processor is very busy.");
}

#[test]
fn a_hog_needs_a_busy_core_for_the_whole_window() {
    assert_eq!(headline(&snap(&[20.0; 20], vec![helium(110.0, GB)])).title, "Helium is using a lot of the processor.");
    assert_eq!(headline(&snap(&[20.0; 20], vec![helium(60.0, GB)])).tone, Tone::Calm);
    let mut quiet_before = [20.0; 20];
    quiet_before[10] = 3.0;
    assert_eq!(headline(&snap(&quiet_before, vec![helium(110.0, GB)])).tone, Tone::Calm);
}

#[test]
fn old_history_is_ignored() {
    let mut v = vec![100.0; 20];
    v.extend([10.0; 17]);
    assert_eq!(headline(&snap(&v, vec![])).tone, Tone::Calm);
}

#[test]
fn low_battery_only_when_running_on_it() {
    let mut s = snap(&[10.0; 20], vec![]);
    for (percent, state, tone) in [
        (20, ChargeState::OnBattery, Tone::Notice), (10, ChargeState::OnBattery, Tone::Alert),
        (21, ChargeState::OnBattery, Tone::Calm), (8, ChargeState::Charging, Tone::Calm),
    ] {
        s.battery = Some(battery(percent, state));
        assert_eq!(headline(&s).tone, tone, "{percent}% {state:?}");
    }
    s.battery = Some(battery(12, ChargeState::OnBattery));
    let h = headline(&s);
    assert_eq!((h.title.as_str(), h.detail.as_str()), ("Battery is at 12%.", "macOS estimates 35 min left. Plug in when you can."));
    s.battery.as_mut().unwrap().os_minutes = None;
    assert_eq!(headline(&s).detail, "Plug in when you can.");
}

#[test]
fn missing_values_do_not_break_or_invent() {
    let mut s = snap(&[], vec![group("Unknown", None)]);
    assert_eq!(headline(&s).title, "Taking the first readings.");
    s.memory = Memory { pressure: Pressure::Critical, ..Default::default() };
    assert_eq!(headline(&s).detail, "macOS reports that little memory is left.");
    let mut odd = snap(&[90.0; 20], vec![helium(f64::NAN, 0)]);
    assert!(!headline(&odd).detail.contains("Helium"));
    odd.memory = Memory::default();
    odd.history = Default::default();
    assert_eq!(headline(&odd).detail, "No readings yet.");
}

#[test]
fn titles_stay_short() {
    let mut g = helium(120.0, GB);
    g.name = "An application with a very long name that goes on and on and on".into();
    assert!(headline(&snap(&[20.0; 20], vec![g])).title.chars().count() < 80);
}

// ---- Numbers ----

#[test]
fn bytes() {
    for (n, t) in [
        (0, "0 KB"), (4096, "4 KB"), (1 << 20, "1 MB"), ((1 << 20) - 1, "1 MB"), (512 << 20, "512 MB"),
        (GB - 1, "1.0 GB"), (GB, "1.0 GB"), (8 * GB, "8.0 GB"), (2_254_857_830, "2.1 GB"),
    ] { assert_eq!(fmt_bytes(n), t, "{n}"); }
}

#[test]
fn cpu_power_and_time() {
    for (n, t) in [(0.0, "0.0%"), (12.34, "12.3%"), (99.96, "100%"), (230.4, "230%"), (-0.1, "0.0%"), (f64::NAN, "-")] { assert_eq!(fmt_cpu(n), t); }
    for (n, t) in [(0.0, "0 mW"), (0.4, "<1 mW"), (450.0, "450 mW"), (999.7, "1.0 W"), (2400.0, "2.4 W"), (f64::INFINITY, "-")] { assert_eq!(fmt_mw(n), t); }
    for (n, t) in [(0, "under 1 min"), (40, "40 min"), (60, "1 h"), (160, "2 h 40 min")] { assert_eq!(fmt_minutes(n), t); }
}

#[test]
fn target() {
    let mut b = battery(50, ChargeState::OnBattery);
    for (v, t) in [
        (TimeToTarget::Estimate { minutes: 160 }, "2 h 40 min until 5%, estimate"), (TimeToTarget::Charging, "Charging"),
        (TimeToTarget::OnAcPower, "Plugged in"), (TimeToTarget::AlreadyAtOrBelow, "Already at or below 5%"),
        (TimeToTarget::Gathering, "Still measuring battery use"), (TimeToTarget::Unavailable, "No estimate available"),
    ] { b.time_to_target = v; assert_eq!(fmt_target(&b), t); }
}

fn plugged(state: ChargeState, flow: Option<f64>, rated_watts: Option<u32>) -> Battery {
    Battery { battery_watts: flow, charger: Some(Charger { rated_watts, input_watts: None }), ..battery(50, state) }
}

#[test]
fn power_line_when_plugged_in() {
    use ChargeState::*;
    for (state, flow, rated, text) in [
        (Charging, Some(-18.2), Some(30), "Charging at 18 W, 30 W charger"),
        (Charging, Some(-18.2), None, "Charging at 18 W"),
        (Charging, Some(-18.2), Some(0), "Charging at 18 W"),
        (Charging, Some(-3.14), Some(30), "Charging at 3.1 W, 30 W charger"),
        (Charging, Some(0.0), Some(30), "Plugged in, hardly charging, 30 W charger"),
        (Charging, None, Some(30), "Charging, reading not in yet, 30 W charger"),
        (Charging, Some(f64::NAN), None, "Charging, reading not in yet"),
        (Full, Some(0.0), Some(30), "Fully charged, 30 W charger"),
        (Full, None, None, "Fully charged"),
        (PluggedNotCharging, Some(0.0), Some(30), "Plugged in, not charging, 30 W charger"),
        (PluggedNotCharging, Some(0.2), None, "Plugged in, not charging"),
        (PluggedNotCharging, Some(-6.0), Some(30), "Charging at 6 W, 30 W charger"),
        (PluggedNotCharging, Some(4.0), Some(30), "Plugged in, but battery still losing 4 W"),
        (Charging, Some(4.04), None, "Plugged in, but battery still losing 4 W"),
        (OnBattery, None, Some(30), "Plugged in, reading not in yet, 30 W charger"),
    ] { assert_eq!(fmt_power(&plugged(state, flow, rated)), text); }
}

#[test]
fn power_line_on_battery() {
    let mut b = battery(50, ChargeState::OnBattery);
    for (flow, text) in [
        (Some(5.1), "Using 5.1 W"), (Some(9.96), "Using 10 W"), (Some(12.4), "Using 12 W"),
        // Zero, or still the charging value from before unplugging.
        (None, "On battery, reading not in yet"), (Some(0.0), "On battery, reading not in yet"), (Some(-18.0), "On battery, reading not in yet"),
    ] { b.battery_watts = flow; assert_eq!(fmt_power(&b), text); }
    // The draw of the whole Mac comes first, as in the trace; the battery's own sensors stand in for it.
    for (system, flow, text) in [
        (Some(7.2), Some(5.1), "Using 7.2 W"), (Some(7.2), None, "Using 7.2 W"),
        (Some(0.0), Some(5.1), "Using 5.1 W"), (Some(f64::NAN), Some(5.1), "Using 5.1 W"), (None, Some(5.1), "Using 5.1 W"),
    ] { (b.system_watts, b.battery_watts) = (system, flow); assert_eq!(fmt_power(&b), text); }
}

#[test]
fn power_from_the_charger() {
    let mut b = plugged(ChargeState::Charging, Some(-18.0), Some(30));
    for (input, text) in [(Some(24.3), Some("Taking 24 W from the charger")), (Some(0.0), None), (None, None), (Some(f64::NAN), None)] {
        b.charger = Some(Charger { rated_watts: Some(30), input_watts: input });
        assert_eq!(fmt_input(&b).as_deref(), text);
    }
    b.charger = None;
    assert_eq!(fmt_input(&b), None);
}

// ---- Descriptions ----

#[test]
fn process_names_match_exactly_or_as_top_cuts_them() {
    for n in ["WindowServer", "kernel_task", "mds", "mds_stores", "mdworker_shared", "launchd", "bird", "com.apple.WebKit.WebContent", "VTDecoderXPCService"] {
        assert!(describe_process(n).is_some(), "{n}");
    }
    assert_eq!(describe_process("VTDecoderXPCServ"), describe_process("VTDecoderXPCService"));
    assert_eq!(describe_process("containermanager"), describe_process("containermanagerd"));
    for n in ["", "md", "MDS", "windowserver", "launchd2", "VTDecoderXPC", "com.apple.audio.", "com.apple.Safari"] {
        assert_eq!(describe_process(n), None, "{n}");
    }
}

#[test]
fn group_descriptions() {
    assert!(describe_group(&helium(1.0, 1)).unwrap().contains("browser"));
    assert_eq!(describe_group(&group("mds", None)), describe_process("mds"));
    // A look-alike outside Apple's folders is not described as Apple's.
    assert_eq!(describe_group(&group("mds", Some("/Applications/mds.app"))), None);
    let mut fake = group("mds", None);
    fake.procs[0].path = Some("/Users/x/bin/mds".into());
    assert_eq!(describe_group(&fake), None);
}

// ---- Quit safety ----

#[test]
fn ordinary_apps_may_be_quit() {
    for p in [
        "/Applications/Helium.app", "/Applications/Utilities/Tool.app", "/System/Applications/Notes.app", "/Users/x/Applications/Mine.app",
        "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app", "/Volumes/Disk/Thing.app",
    ] { assert_eq!(quit_check(&group("Thing", Some(p)), OWN), Ok(500), "{p}"); }
}

#[test]
fn system_parts_and_odd_places_may_not() {
    for p in [
        "/System/Library/CoreServices/Finder.app", "/System/Library/CoreServices/Anything.app", "/System/Library/PrivateFrameworks/X.app",
        "/Library/Application Support/X.app", "/usr/libexec/X.app", "/Applications/../System/Library/X.app", "/Applications/NotABundle",
        "/ApplicationsFake/X.app", "Applications/X.app", "",
    ] { assert!(quit_check(&group("Thing", Some(p)), OWN).is_err(), "{p}"); }
    assert!(quit_check(&group("mds", None), OWN).is_err());
}

#[test]
fn essential_names_and_ids_are_refused_anywhere() {
    for n in ["Finder", "Dock", "SystemUIServer", "ControlCenter", "loginwindow", "WindowManager", "NotificationCenter", "Spotlight", "finder"] {
        assert!(quit_check(&group(n, Some("/Applications/X.app")), OWN).is_err(), "{n}");
    }
    let mut g = group("Thing", Some("/Applications/X.app"));
    g.bundle_id = Some("com.apple.finder".into());
    assert!(quit_check(&g, OWN).is_err());
}

#[test]
fn never_ourselves_even_as_a_helper() {
    let mut g = group("Thing", Some("/Applications/X.app"));
    assert!(quit_check(&g, 500).is_err());
    g.procs.push(proc(OWN, me(), "helper"));
    assert!(quit_check(&g, OWN).is_err());
}

#[test]
fn main_process_must_be_present_and_ours() {
    let base = group("Thing", Some("/Applications/X.app"));
    let mut g = base.clone();
    g.main_pid = None;
    assert!(quit_check(&g, OWN).is_err());
    g.main_pid = Some(501);
    assert!(quit_check(&g, OWN).is_err());
    g = base.clone();
    g.procs[0].uid = me().wrapping_add(1);
    assert!(quit_check(&g, OWN).is_err());
    for pid in [1, 0, -1] {
        g = base.clone();
        g.main_pid = Some(pid);
        g.procs[0].pid = pid;
        assert!(quit_check(&g, OWN).is_err(), "{pid}");
    }
}
