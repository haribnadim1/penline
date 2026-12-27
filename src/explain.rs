//! Plain English for the numbers. Fixed rules only: same snapshot, same words.
use crate::{model::*, safety};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone { Calm, Notice, Alert }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Headline {
    pub title: String,
    pub detail: String,
    pub tone: Tone,
}

/// CPU wording uses the average of this many seconds, never the last sample alone.
const CPU_WINDOW_S: f64 = 30.0;
const CPU_BUSY: f64 = 75.0;
/// One core, with a little slack.
const HOG: f64 = 90.0;
const BATTERY_LOW: u8 = 20;
const BATTERY_VERY_LOW: u8 = 10;

pub fn headline(s: &Snapshot) -> Headline {
    let cpu = CpuWindow::from(s);
    // macOS can flip between levels every few seconds near the limit. Hold the message, so it can be read.
    let held = s.history.iter().any(|p| p.pressure != Pressure::Normal
        && s.at.saturating_duration_since(p.at).as_secs() < PRESSURE_HOLD_S);
    match if held && s.memory.pressure == Pressure::Normal { Pressure::Warning } else { s.memory.pressure } {
        Pressure::Critical => return memory_headline(s, "Memory is very tight.", Tone::Alert),
        Pressure::Warning => return memory_headline(s, "Memory is tight.", Tone::Notice),
        Pressure::Normal => {}
    }
    if let Some(w) = &cpu {
        if w.average >= CPU_BUSY {
            return busy_headline(s, w);
        }
        if let Some(h) = hog_headline(s, w) {
            return h;
        }
    }
    if let Some(h) = s.battery.as_ref().and_then(battery_headline) {
        return h;
    }
    calm_headline(s, cpu.as_ref())
}

const PRESSURE_HOLD_S: u64 = 20;

struct CpuWindow { average: f64, lowest: f64, seconds: u64 }

impl CpuWindow {
    /// None until there are enough readings to speak of an average.
    fn from(s: &Snapshot) -> Option<Self> {
        let (mut n, mut sum, mut lowest, mut span) = (0u32, 0.0, f64::MAX, 0.0f64);
        for p in s.history.iter() {
            let age = s.at.saturating_duration_since(p.at).as_secs_f64();
            if age <= CPU_WINDOW_S && p.cpu_busy.is_finite() {
                n += 1;
                sum += p.cpu_busy;
                lowest = lowest.min(p.cpu_busy);
                span = span.max(age);
            }
        }
        (n >= 4 && span >= 5.0).then(|| Self { average: sum / f64::from(n), lowest, seconds: span.round() as u64 })
    }
}

fn top(s: &Snapshot, m: Metric) -> Option<(&Group, f64)> {
    s.groups.iter()
        .filter_map(|g| g.value(m).filter(|v| v.is_finite() && *v > 0.0).map(|v| (g, v)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

fn may_quit(g: &Group) -> bool { safety::quit_check(g, std::process::id() as i32).is_ok() }

/// Keeps titles short when a process has a very long name.
fn short(name: &str) -> String {
    if name.chars().count() <= 32 { return name.to_string(); }
    let mut t: String = name.chars().take(31).collect();
    t.truncate(t.trim_end().len());
    t.push('…');
    t
}

fn memory_headline(s: &Snapshot, title: &str, tone: Tone) -> Headline {
    let first = top(s, Metric::Memory);
    // Naming a part of macOS helps nobody, so name the biggest app instead and say so.
    if first.is_some_and(|(g, _)| !may_quit(g)) {
        let app = s.groups.iter().filter(|g| may_quit(g)).filter_map(|g| Some((g, g.mem_bytes?))).max_by_key(|(_, b)| *b);
        if let Some((g, bytes)) = app {
            let detail = format!("Of your apps, {} is using the most, {}.", short(&g.name), fmt_bytes(bytes));
            return Headline { title: title.into(), detail, tone };
        }
    }
    let detail = match first {
        Some((g, bytes)) => {
            let tip = if !may_quit(g) { "" }
                else if is_browser(g) { " Closing tabs you do not need can free some." }
                else { " If you do not need it, save your work and quit it." };
            format!("{} is using the most, {}.{tip}", short(&g.name), fmt_bytes(bytes as u64))
        }
        None if s.memory.total > 0 => format!("{} of {} is in use.", fmt_bytes(s.memory.used), fmt_bytes(s.memory.total)),
        None => "macOS reports that little memory is left.".into(),
    };
    Headline { title: title.into(), detail, tone }
}

fn busy_headline(s: &Snapshot, w: &CpuWindow) -> Headline {
    let mut detail = format!("It averaged {:.0}% busy over the last {} seconds.", w.average, w.seconds);
    if let Some((g, v)) = top(s, Metric::Cpu) {
        detail += &format!(" {} is using the most, {}.", short(&g.name), cores_used(v, s.cpu.cores));
        if g.name == "kernel_task" { detail += KERNEL_HINT; }
    }
    Headline { title: "The processor is very busy.".into(), detail, tone: Tone::Notice }
}

const KERNEL_HINT: &str = " macOS sometimes does this to keep the Mac cool.";

/// There is no per-app history, so an app is only named when the whole Mac has also been
/// at least this busy for the full window. A single spike never gets here.
fn hog_headline(s: &Snapshot, w: &CpuWindow) -> Option<Headline> {
    let (g, v) = top(s, Metric::Cpu)?;
    if s.cpu.cores == 0 || v < HOG || w.lowest < HOG / f64::from(s.cpu.cores) { return None; }
    let mut detail = format!("{} in the latest reading.", capital(&cores_used(v, s.cpu.cores)));
    if g.name == "kernel_task" { detail += KERNEL_HINT; }
    else if may_quit(g) { detail += " If you did not expect this, save your work and quit it."; }
    Some(Headline { title: format!("{} is using a lot of the processor.", short(&g.name)), detail, tone: Tone::Notice })
}

fn battery_headline(b: &Battery) -> Option<Headline> {
    if b.state != ChargeState::OnBattery || b.charger.is_some() || b.percent > BATTERY_LOW { return None; }
    let left = b.os_minutes.map(|m| format!("macOS estimates {} left. ", fmt_minutes(m))).unwrap_or_default();
    let (tip, tone) = if b.percent <= BATTERY_VERY_LOW { ("Plug in soon.", Tone::Alert) } else { ("Plug in when you can.", Tone::Notice) };
    Some(Headline { title: format!("Battery is at {}%.", b.percent), detail: format!("{left}{tip}"), tone })
}

fn calm_headline(s: &Snapshot, cpu: Option<&CpuWindow>) -> Headline {
    let mut parts = Vec::with_capacity(2);
    if let Some(w) = cpu { parts.push(format!("The processor averaged {:.0}% busy", w.average)); }
    if s.memory.total > 0 {
        let m = format!("{} of {} memory is in use", fmt_bytes(s.memory.used), fmt_bytes(s.memory.total));
        parts.push(m);
    }
    let detail = if parts.is_empty() { "No readings yet.".into() } else { parts.join(", and ") + "." };
    let title = if cpu.is_some() { "Your Mac is running comfortably." } else { "Taking the first readings." };
    Headline { title: title.into(), detail, tone: Tone::Calm }
}

fn cores_used(percent: f64, cores: u32) -> String {
    if cores == 0 { format!("about {:.1} cores", percent / 100.0) } else { format!("about {:.1} of {cores} cores", percent / 100.0) }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

// ---- Numbers ----

/// 1024-based like Activity Monitor, one decimal from 1 GB up.
pub fn fmt_bytes(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    let (mb, gb) = (kb / 1024.0, kb / 1024.0 / 1024.0);
    // Compare rounded values, so nothing is ever shown as "1024 MB".
    if kb.round() < 1024.0 { format!("{kb:.0} KB") }
    else if mb.round() < 1024.0 { format!("{mb:.0} MB") }
    else { format!("{gb:.1} GB") }
}

/// Does not care about the scale: per-core and whole-Mac percent look the same.
pub fn fmt_cpu(percent: f64) -> String {
    if !percent.is_finite() { return "-".into(); }
    let p = percent.max(0.0);
    if p < 99.95 { format!("{p:.1}%") } else { format!("{p:.0}%") }
}

pub fn fmt_mw(mw: f64) -> String {
    if !mw.is_finite() { return "-".into(); }
    let mw = mw.max(0.0);
    if mw == 0.0 { "0 mW".into() }
    else if mw < 1.0 { "<1 mW".into() }
    else if mw < 999.5 { format!("{mw:.0} mW") }
    else { format!("{:.1} W", mw / 1000.0) }
}

pub fn fmt_minutes(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, 0) => "under 1 min".into(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

pub fn fmt_target(b: &Battery) -> String {
    let t = b.target_percent;
    match b.time_to_target {
        TimeToTarget::Estimate { minutes } => format!("{} until {t}%, estimate", fmt_minutes(minutes)),
        TimeToTarget::Charging => "Charging".into(),
        TimeToTarget::OnAcPower => "Plugged in".into(),
        TimeToTarget::AlreadyAtOrBelow => format!("Already at or below {t}%"),
        TimeToTarget::Gathering => "Still measuring battery use".into(),
        TimeToTarget::Unavailable => "No estimate available".into(),
    }
}

/// "5.1 W", "4 W", "18 W": short enough for a narrow column.
fn watts(w: f64) -> String {
    let w = if w < 9.95 { (w * 10.0).round() / 10.0 } else { w.round() };
    format!("{w} W")
}

/// The one line about power going into or out of the battery.
pub fn fmt_power(b: &Battery) -> String {
    /// Smaller flows would print as "0 W".
    const SHOWN: f64 = 0.05;
    /// Below this a plugged-in battery is resting, not losing charge.
    const REAL_FLOW: f64 = 0.5;
    let flow = b.battery_watts.filter(|w| w.is_finite());
    if b.state == ChargeState::OnBattery && b.charger.is_none() {
        // The same choice as the trace in engine.rs, so the line and the chart agree.
        let real = |w: &f64| w.is_finite() && *w >= SHOWN;
        return match b.system_watts.filter(real).or(flow.filter(real)) {
            Some(w) => format!("Using {}", watts(w)),
            None => "On battery, reading not in yet".into(),
        };
    }
    let rating = b.charger.and_then(|c| c.rated_watts).filter(|w| *w > 0).map(|w| format!(", {w} W charger")).unwrap_or_default();
    match (b.state, flow) {
        (_, Some(w)) if w >= REAL_FLOW => format!("Plugged in, but battery still losing {}", watts(w)),
        (ChargeState::Charging, Some(w)) if w <= -SHOWN => format!("Charging at {}{rating}", watts(-w)),
        (_, Some(w)) if w <= -REAL_FLOW => format!("Charging at {}{rating}", watts(-w)),
        (ChargeState::Charging, Some(_)) => format!("Plugged in, hardly charging{rating}"),
        (ChargeState::Charging, None) => format!("Charging, reading not in yet{rating}"),
        (ChargeState::Full, _) => format!("Fully charged{rating}"),
        (ChargeState::PluggedNotCharging, _) => format!("Plugged in, not charging{rating}"),
        (ChargeState::OnBattery, _) => format!("Plugged in, reading not in yet{rating}"),
    }
}

/// Live power from the charger: runs the Mac and charges the battery, so it is more than the charging power.
pub fn fmt_input(b: &Battery) -> Option<String> {
    let w = b.charger?.input_watts.filter(|w| w.is_finite() && *w >= 0.05)?;
    Some(format!("Taking {} from the charger", watts(w)))
}

// ---- What is this? ----

const BROWSERS: &[&str] = &[
    "net.imput.helium", "com.google.Chrome", "com.brave.Browser", "org.mozilla.firefox", "com.apple.Safari",
    "com.microsoft.edgemac", "org.chromium.Chromium",
];

fn is_browser(g: &Group) -> bool { g.bundle_id.as_deref().is_some_and(|id| BROWSERS.contains(&id)) }

const APPS: &[(&str, &str)] = &[
    ("com.apple.Safari", "Apple's web browser. Web pages run in separate helper processes, so more open tabs usually means more processes."),
    ("org.mozilla.firefox", "A web browser. Web pages run in separate helper processes, so more open tabs usually means more processes."),
    ("com.apple.finder", "Shows your files, folders and desktop. Copying files and working out folder sizes happen here."),
    ("com.apple.dock", "Draws the Dock and Mission Control."),
    ("com.apple.controlcenter", "Runs Control Center and many of the icons in the menu bar."),
    ("com.apple.notificationcenterui", "Shows notifications and the widgets next to them."),
    ("com.apple.Spotlight", "The Spotlight search window. The search index itself is built by other processes, such as mds_stores."),
    ("com.apple.Terminal", "Apple's command line app. Commands you start in it may be counted here too."),
    ("com.apple.ActivityMonitor", "Apple's own monitor. Reading every process takes some processor time."),
];
const CHROMIUM: &str = "A web browser. Tabs and extensions run in their own helper processes, so more of them usually means more processes and memory.";

pub fn describe_group(g: &Group) -> Option<&'static str> {
    if let Some(id) = g.bundle_id.as_deref() {
        if let Some((_, text)) = APPS.iter().find(|(k, _)| *k == id) { return Some(text); }
        if is_browser(g) { return Some(CHROMIUM); }
    }
    // Another app may use the same name as a macOS process; only trust names in Apple's folders.
    if g.bundle_path.as_deref().is_some_and(|p| !apple_place(p)) { return None; }
    let main = g.main_pid.and_then(|pid| g.procs.iter().find(|p| p.pid == pid)).or_else(|| {
        let first = g.procs.first()?;
        g.procs.iter().all(|p| p.name == first.name).then_some(first)
    });
    match main {
        Some(p) if p.path.as_deref().is_some_and(|p| !apple_place(p)) => None,
        Some(p) => describe_process(&p.name),
        None => describe_process(&g.name),
    }
}

fn apple_place(p: &Path) -> bool {
    ["/System", "/usr/libexec", "/usr/sbin", "/usr/bin", "/sbin", "/bin", "/Library/Apple"].iter().any(|r| p.starts_with(r))
}

/// Name lookup only: check where the executable lives first if the name may not be Apple's.
pub fn describe_process(name: &str) -> Option<&'static str> {
    if let Some((_, text)) = PROCESSES.iter().find(|(k, _)| *k == name) { return Some(text); }
    // `top` cuts names to 16 characters. Accept such a name only if it can mean one thing.
    // Cut right after a dot, as in "com.apple.audio.", it says nothing.
    if name.len() != 16 || name.ends_with('.') { return None; }
    let mut hits = PROCESSES.iter().filter(|(k, _)| k.len() > 16 && k.as_bytes().starts_with(name.as_bytes())).map(|(_, t)| *t);
    let first = hits.next()?;
    hits.all(|t| t == first).then_some(first)
}

const CLOUDKIT: &str = "Syncs app data with iCloud through CloudKit.";
const ICONS: &str = "Prepares app and file icons and keeps them in a shared cache.";
const LOGS: &str = "Collects and stores the system log for macOS and apps.";
const POWER_LOG: &str = "Records power and performance statistics for macOS.";
const CONTAINERS: &str = "Manages the private folders that keep sandboxed apps apart.";
const SPOTLIGHT_WORKER: &str = "Reads new and changed files for Spotlight search. Several can run at once.";
const XPROTECT: &str = "Part of XProtect, the malware protection built into macOS.";

const PROCESSES: &[(&str, &str)] = &[
    ("kernel_task", "The core of macOS. High processor use here can be macOS keeping the chip cool by leaving less time for other work."),
    ("launchd", "The first process macOS starts. It starts and manages the other background processes."),
    ("WindowServer", "Draws all windows on the screen. More windows, displays and animation give it more work."),
    ("WindowManager", "Handles window arrangement features such as Stage Manager."),
    ("Dock", "Draws the Dock and Mission Control."),
    ("Finder", "Shows your files, folders and desktop."),
    ("ControlCenter", "Runs Control Center and many of the icons in the menu bar."),
    ("NotificationCenter", "Shows notifications and the widgets next to them."),
    ("SystemUIServer", "Runs some of the items in the menu bar."),
    ("loginwindow", "Manages logging in, logging out and your user session."),
    ("WallpaperAgent", "Shows the desktop wallpaper."),
    ("mds", "The main Spotlight process. It serves searches and manages indexing."),
    ("mds_stores", "Keeps the Spotlight search index. It can be busy for a while after many files change."),
    ("mdworker", SPOTLIGHT_WORKER),
    ("mdworker_shared", SPOTLIGHT_WORKER),
    ("corespotlightd", "Indexes content that apps offer to Spotlight search, such as messages and notes."),
    ("coreaudiod", "Handles sound going in and out of the Mac."),
    ("systemsoundserverd", "Part of the macOS sound system."),
    ("audioclocksyncd", "Keeps audio clocks in step between networked audio devices."),
    ("bluetoothd", "Manages Bluetooth connections."),
    ("airportd", "Manages the Wi-Fi interface."),
    ("WiFiAgent", "Does Wi-Fi tasks for the logged-in user."),
    ("trustd", "Checks whether security certificates can be trusted, for example when an app opens a secure connection."),
    ("nsurlsessiond", "Does downloads and uploads in the background for apps."),
    ("cloudd", CLOUDKIT),
    ("bird", "Syncs iCloud Drive documents."),
    ("fileproviderd", "Connects cloud storage services with Finder and your files."),
    ("filecoordinationd", "Lets several apps use the same file without getting in each other's way."),
    ("photoanalysisd", "Looks through your photo library for people, scenes and objects, for search and Memories."),
    ("photolibraryd", "Handles all requests to your photo library."),
    ("mediaanalysisd", "Analyses photos and videos in the background."),
    ("backupd", "Makes Time Machine backups."),
    ("softwareupdated", "Looks for, downloads and installs macOS updates."),
    ("mobileassetd", "Downloads extra macOS content, such as voices, fonts and language data."),
    ("syspolicyd", "Decides whether apps are allowed to open. This is part of Gatekeeper."),
    ("XprotectService", XPROTECT),
    ("xprotectd", XPROTECT),
    ("amfid", "Checks that running programs have not been changed, using their code signature."),
    ("tccd", "Manages privacy permissions, such as access to the camera, microphone and files."),
    ("sandboxd", "Works with the macOS sandbox, which limits what apps can reach."),
    ("taskgated", "Controls which programs may inspect or control other programs."),
    ("sysmond", "Supplies process information to monitoring tools such as Activity Monitor."),
    ("runningboardd", "Tracks which apps are in use and which can be paused or slowed down."),
    ("distnoted", "Passes short messages between apps. Several copies are normal."),
    ("notifyd", "Passes simple system notices between processes. These are not the alerts you see."),
    ("cfprefsd", "Reads and saves settings for apps and macOS."),
    ("logd", LOGS),
    ("logd_helper", LOGS),
    ("syslogd", "Handles messages for the older system log."),
    ("fseventsd", "Records which folders changed, so Spotlight, backups and apps can keep up."),
    ("powerd", "Manages sleep, wake and other energy settings."),
    ("thermalmonitord", "Watches the temperature of the Mac."),
    ("corebrightnessd", "Manages display brightness features such as Night Shift."),
    ("mDNSResponder", "Looks up internet addresses and finds nearby devices on the network."),
    ("configd", "Keeps track of system settings, mainly the network setup."),
    ("symptomsd", "Watches the health of network connections."),
    ("networkserviceproxy", "Manages the network proxy that Apple's own services use."),
    ("socketfilterfw", "The firewall built into macOS."),
    ("nehelper", "Manages settings for VPNs and other network extensions."),
    ("netbiosd", "Handles names on Windows-style networks, for file sharing."),
    ("apsd", "Receives push notifications from Apple's servers."),
    ("usernoted", "Handles notifications for apps."),
    ("donotdisturbd", "Manages Focus and Do Not Disturb."),
    ("opendirectoryd", "Handles user accounts and directory lookups."),
    ("securityd", "Protects keychain items and does cryptographic work for apps."),
    ("secd", "Controls access to the passwords and keys in your keychain."),
    ("coreauthd", "Handles sign-in checks such as Touch ID and password prompts."),
    ("biometrickitd", "Supports Touch ID."),
    ("ctkd", "Supports smart cards and other security tokens."),
    ("diskarbitrationd", "Notices when disks are connected and mounts them."),
    ("storagekitd", "Does disk work for tools such as Disk Utility."),
    ("apfsd", "Does upkeep on disks that use Apple's file system, including encryption."),
    ("revisiond", "Stores earlier versions of documents."),
    ("deleted", "Keeps track of files that can be cleared when disk space runs low."),
    ("containermanagerd", CONTAINERS),
    ("containermanagerd_system", CONTAINERS),
    ("lsd", "Keeps track of installed apps and which files they open."),
    ("launchservicesd", "Keeps track of the apps that are running."),
    ("coreservicesd", "Supplies basic services that many apps rely on."),
    ("iconservicesd", ICONS),
    ("iconservicesagent", ICONS),
    ("pkd", "Manages the extensions that apps add to macOS."),
    ("pboard", "Runs the clipboard."),
    ("fontd", "Makes fonts available to apps."),
    ("locationd", "Works out where the Mac is, and controls which apps may know."),
    ("routined", "Learns the places you visit often, to predict later visits."),
    ("sharingd", "Runs AirDrop, Handoff and Instant Hotspot."),
    ("suggestd", "Reads content from apps such as Mail and Messages to make suggestions."),
    ("duetexpertd", "Powers personal suggestions in macOS."),
    ("assistantd", "Part of Siri."),
    ("parsecd", "Fetches suggestions for Siri, Spotlight and Safari."),
    ("modelmanagerd", "Loads and runs the machine learning models built into macOS."),
    ("generativeexperiencesd", "Powers on-device writing and summary features."),
    ("contactsd", "Manages your contacts for the apps that use them."),
    ("calaccessd", "Manages your calendar data for the apps that use it."),
    ("callservicesd", "Keeps track of phone and FaceTime calls."),
    ("CommCenter", "Lets the Mac make and receive phone calls."),
    ("homed", "Manages your home and its HomeKit accessories."),
    ("appstoreagent", "Works in the background for the App Store."),
    ("searchpartyd", "Part of the Find My network."),
    ("usbmuxd", "Talks to an iPhone or iPad over USB or Wi-Fi."),
    ("biomesyncd", "Syncs data between devices that use the same account."),
    ("replayd", "Handles screen recording for apps."),
    ("gamepolicyd", "Adjusts system resources while a game is running."),
    ("universalaccessd", "Runs accessibility features."),
    ("AppleSpell", "Checks spelling for apps."),
    ("oahd", "Part of Rosetta, which runs apps made for Intel Macs."),
    ("timed", "Keeps the clock accurate."),
    ("watchdogd", "Checks that macOS is still responding."),
    ("UserEventAgent", "Watches for system events and starts work when they happen."),
    ("analyticsd", "Collects diagnostic and usage data."),
    ("systemstats", POWER_LOG),
    ("PerfPowerServices", POWER_LOG),
    ("ReportCrash", "Writes a report when an app crashes."),
    ("spindump", "Writes a report when an app stops responding."),
    ("com.apple.WebKit", "Part of WebKit, the web engine used by Safari and by other apps that show web pages."),
    ("com.apple.WebKit.WebContent", "Runs web pages for Safari or another app that shows web content. Each page can have its own process."),
    ("com.apple.WebKit.Networking", "Loads web content from the network for Safari or another app."),
    ("com.apple.WebKit.GPU", "Draws graphics and plays media from web pages for Safari or another app."),
    ("VTDecoderXPCService", "Decodes video for another app, such as a browser playing a clip."),
    ("com.apple.audio.SandboxHelper", "Helps sandboxed apps use the sound system."),
];
