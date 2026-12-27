//! `--dump`: the app's own numbers as text, to compare with ps, top and pmset.
//! Totals are "key<TAB>text<TAB>raw value" so scripts can read them.
use crate::{engine::Sampler, explain::*, model::*};
use std::{
    collections::HashMap,
    fmt::Display,
    io::{self, BufWriter, Write},
    time::{Duration, Instant},
};

const EVERY: f64 = 2.0;
const TARGET_PERCENT: u8 = 5;

/// CPU and energy are averages of the readings in the window; memory is the last reading.
#[derive(Default)]
struct Mean { cpu: (f64, u32), energy: (f64, u32) }

impl Mean {
    fn add(&mut self, cpu: Option<f64>, energy: Option<f64>) {
        for (slot, v) in [(&mut self.cpu, cpu), (&mut self.energy, energy)] {
            if let Some(v) = v { slot.0 += v; slot.1 += 1; }
        }
    }
    fn of((sum, n): (f64, u32)) -> Option<f64> { (n > 0).then(|| sum / f64::from(n)) }
}

pub fn run(secs: f64) {
    let secs = if secs.is_finite() { secs.clamp(EVERY, 3600.0) } else { 10.0 };
    let mut sampler = Sampler::new();
    let start = Instant::now();
    sampler.sample(TARGET_PERCENT, true); // baseline: rates need two readings
    let (mut groups, mut procs) = (HashMap::<String, Mean>::new(), HashMap::<i32, Mean>::new());
    let steps = (secs / EVERY).round().max(1.0) as u32;
    let mut last = None;
    for i in 1..=steps {
        let due = start + Duration::from_secs_f64(secs * f64::from(i) / f64::from(steps));
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let snap = sampler.sample(TARGET_PERCENT, true);
        for g in &snap.groups {
            groups.entry(g.key.clone()).or_default().add(g.cpu_percent, g.cpu_energy_mw);
            for p in &g.procs { procs.entry(p.pid).or_default().add(p.cpu_percent, p.cpu_energy_mw); }
        }
        last = Some(snap);
    }
    let Some(snap) = last else { return };
    let mut out = BufWriter::new(io::stdout().lock());
    // An error here means the reader went away (for example `| head`).
    let _ = write_all(&mut out, &snap, &groups, &procs, start.elapsed().as_secs_f64()).and_then(|()| out.flush());
}

fn opt<T>(v: Option<T>, f: impl Fn(T) -> String) -> String { v.map_or_else(|| "-".into(), f) }
fn clean(s: &str) -> String { s.replace(|c: char| c.is_control(), " ") }

fn row(o: &mut impl Write, key: &str, text: impl Display, raw: impl Display) -> io::Result<()> {
    writeln!(o, "{key}\t{text}\t{raw}")
}

fn write_all(o: &mut impl Write, s: &Snapshot, groups: &HashMap<String, Mean>, procs: &HashMap<i32, Mean>, secs: f64) -> io::Result<()> {
    let h = headline(s);
    writeln!(o, "# headline ({:?})\n{}\n{}\n", h.tone, clean(&h.title), clean(&h.detail))?;

    writeln!(o, "# totals")?;
    row(o, "window_seconds", format_args!("{secs:.1}"), format_args!("{secs:.3}"))?;
    // history holds one point per reading in this window, the baseline has none.
    let n = s.history.len() as f64;
    let busy = (n > 0.0).then(|| s.history.iter().map(|p| p.cpu_busy).sum::<f64>() / n);
    row(o, "cpu_busy_mean", opt(busy, fmt_cpu), opt(busy, |v| format!("{v:.2}")))?;
    row(o, "cpu_user_last", fmt_cpu(s.cpu.user), format_args!("{:.2}", s.cpu.user))?;
    row(o, "cpu_system_last", fmt_cpu(s.cpu.system), format_args!("{:.2}", s.cpu.system))?;
    row(o, "cores", s.cpu.cores, s.cpu.cores)?;
    let m = &s.memory;
    for (k, v) in [
        ("mem_total", m.total), ("mem_used", m.used), ("mem_app", m.app), ("mem_wired", m.wired),
        ("mem_compressed", m.compressed), ("mem_cached", m.cached), ("mem_free", m.free),
        ("swap_used", m.swap_used), ("swap_total", m.swap_total),
    ] { row(o, k, fmt_bytes(v), v)?; }
    let level = match m.pressure { Pressure::Normal => 1, Pressure::Warning => 2, Pressure::Critical => 4 };
    row(o, "pressure", format_args!("{:?}", m.pressure), level)?;
    match &s.battery {
        None => row(o, "battery", "none", "-")?,
        Some(b) => {
            let watts = |w: f64| format!("{w:.2} W");
            let raw = |w: f64| format!("{w:.3}");
            row(o, "battery_percent", format_args!("{}%", b.percent), b.percent)?;
            row(o, "battery_state", format_args!("{:?}", b.state), "-")?;
            row(o, "power", fmt_power(b), "-")?;
            let rated = b.charger.and_then(|c| c.rated_watts);
            row(o, "charger_rated_watts", opt(rated, |v| format!("{v} W")), opt(rated, |v| v.to_string()))?;
            row(o, "charger_input_watts", opt(fmt_input(b), |v| v), opt(b.charger.and_then(|c| c.input_watts), raw))?;
            row(o, "battery_watts", opt(b.battery_watts, watts), opt(b.battery_watts, raw))?;
            row(o, "system_watts", opt(b.system_watts, watts), opt(b.system_watts, raw))?;
            row(o, "os_minutes", opt(b.os_minutes, fmt_minutes), opt(b.os_minutes, |v| v.to_string()))?;
            row(o, "target", fmt_target(b), b.target_percent)?;
            row(o, "cycles", opt(b.cycles, |v| v.to_string()), opt(b.cycles, |v| v.to_string()))?;
            row(o, "health_percent", opt(b.health_percent, |v| format!("{v:.0}%")), opt(b.health_percent, raw))?;
            row(o, "temperature_c", opt(b.temperature_c, |v| format!("{v:.1} C")), opt(b.temperature_c, raw))?;
        }
    }

    let empty = Mean::default();
    let mean = |g: &Group| groups.get(&g.key).unwrap_or(&empty);
    top_groups(o, s, "cpu, average, 100% = one core", |g| Mean::of(mean(g).cpu), fmt_cpu)?;
    top_groups(o, s, "memory, last reading", |g| g.mem_bytes.map(|b| b as f64), |v| fmt_bytes(v as u64))?;
    top_groups(o, s, "cpu energy, average, + means some processes are not counted", |g| Mean::of(mean(g).energy), fmt_mw)?;

    writeln!(o, "\n# processes (cpu and energy are averages over the window)")?;
    writeln!(o, "pid\tuid\tsource\tcpu%\tfootprint_bytes\tenergy_mw\tgroup\tname")?;
    let mut all: Vec<(&Proc, &Group)> = s.groups.iter().flat_map(|g| g.procs.iter().map(move |p| (p, g))).collect();
    all.sort_by_key(|(p, _)| p.pid);
    for (p, g) in all {
        let m = procs.get(&p.pid).unwrap_or(&empty);
        writeln!(o, "{}\t{}\t{:?}\t{}\t{}\t{}\t{}\t{}", p.pid, p.uid, p.source,
            opt(Mean::of(m.cpu), |v| format!("{v:.2}")), opt(p.mem_bytes, |v| v.to_string()),
            opt(Mean::of(m.energy), |v| format!("{v:.2}")), clean(&g.name), clean(&p.name))?;
    }
    Ok(())
}

fn top_groups(o: &mut impl Write, s: &Snapshot, title: &str, value: impl Fn(&Group) -> Option<f64>, fmt: impl Fn(f64) -> String) -> io::Result<()> {
    writeln!(o, "\n# top 12 by {title}")?;
    let mut rows: Vec<(f64, &Group)> = s.groups.iter().filter_map(|g| value(g).map(|v| (v, g))).collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let energy = title.contains("energy");
    for (v, g) in rows.into_iter().take(12) {
        let mark = if energy && g.energy_partial { "+" } else { "" };
        writeln!(o, "{}{mark}\t{}\t{} processes", fmt(v), clean(&g.name), g.procs.len())?;
    }
    Ok(())
}
