//! Every process, its CPU, memory and energy, grouped by the app it belongs to.
use crate::model::{Group, Proc, Source};
use objc2_core_foundation::{CFBundle, CFString, CFURL};
use std::{
    collections::HashMap,
    ffi::{OsStr, c_int, c_void},
    io::Read,
    mem::{size_of, transmute, zeroed},
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Two direct readings closer than this are noise (the engine can wake early).
const MIN_GAP_NS: u64 = 250_000_000;
/// A process this young may still exec into something else under the same name.
const YOUNG_US: u64 = 10_000_000;
/// Run a tool a little early rather than a whole sample late.
const SLACK: Duration = Duration::from_millis(250);
/// After a first or an old `ps` reading, follow up soon so the numbers describe now.
const PS_FOLLOW_UP: Duration = Duration::from_secs(2);
const PS_LONG_GAP_NS: u64 = 30_000_000_000;

// ---------------------------------------------------------------- kernel ABI

/// `struct rusage_info_v6` from sys/resource.h; libc 0.2.192 stops at v4.
#[repr(C)]
#[allow(dead_code)] // the kernel fills all of it, few fields are read
struct RusageV6 {
    v4: libc::rusage_info_v4,
    ri_flags: u64,
    ri_user_ptime: u64,
    ri_system_ptime: u64,
    ri_pinstructions: u64,
    ri_pcycles: u64,
    ri_energy_nj: u64,
    ri_penergy_nj: u64,
    ri_secure_time_in_system: u64,
    ri_secure_ptime_in_system: u64,
    ri_neural_footprint: u64,
    ri_lifetime_max_neural_footprint: u64,
    ri_interval_max_neural_footprint: u64,
    ri_reserved: [u64; 9],
}
const RUSAGE_INFO_V6: c_int = 6;
// Values printed by clang from the macOS SDK.
const _: () = assert!(size_of::<RusageV6>() == 464);
const _: () = assert!(std::mem::offset_of!(RusageV6, ri_energy_nj) == 336);

/// `struct kinfo_proc` (sys/sysctl.h) is not in libc. Only these fields are needed; offsets come from clang's offsetof.
mod kinfo {
    pub const SIZE: usize = 648;
    pub const START_SEC: usize = 0;
    pub const START_USEC: usize = 8;
    pub const STAT: usize = 36;
    pub const PID: usize = 40;
    pub const COMM: usize = 243;
    pub const COMM_LEN: usize = 17;
    pub const UID: usize = 420;
    pub const PPID: usize = 560;
}

#[derive(Clone, Copy)]
struct Kinfo {
    pid: i32,
    ppid: i32,
    uid: u32,
    /// Wall clock start in microseconds; fixed for the life of the process, also across exec.
    start_us: u64,
    comm: [u8; kinfo::COMM_LEN],
    zombie: bool,
}

impl Kinfo {
    /// `b` is one kinfo_proc record.
    fn read(b: &[u8]) -> Self {
        fn at<const N: usize>(b: &[u8], offset: usize) -> [u8; N] {
            b[offset..offset + N].try_into().unwrap()
        }
        let sec = i64::from_ne_bytes(at(b, kinfo::START_SEC)).max(0) as u64;
        let usec = i32::from_ne_bytes(at(b, kinfo::START_USEC)).max(0) as u64;
        Self {
            pid: i32::from_ne_bytes(at(b, kinfo::PID)),
            ppid: i32::from_ne_bytes(at(b, kinfo::PPID)),
            uid: u32::from_ne_bytes(at(b, kinfo::UID)),
            start_us: sec * 1_000_000 + usec,
            comm: at(b, kinfo::COMM),
            zombie: u32::from(b[kinfo::STAT]) == libc::SZOMB,
        }
    }
}

/// Fills `out` with all processes of all users, pid 0 included. One call, about 0.2 ms;
/// unlike proc_listallpids it also gives the start time of other users' processes.
fn list_processes(raw: &mut Vec<u8>, out: &mut Vec<Kinfo>) -> bool {
    out.clear();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL];
    let mut call = |buf: *mut c_void, len: &mut usize| unsafe {
        libc::sysctl(mib.as_mut_ptr(), 3, buf, len, std::ptr::null_mut(), 0) == 0
    };
    for _ in 0..4 {
        let mut len = raw.len();
        if len > 0 && call(raw.as_mut_ptr().cast(), &mut len) {
            out.extend(raw[..len].chunks_exact(kinfo::SIZE).map(Kinfo::read));
            return !out.is_empty();
        }
        // Empty or too small: ask for the size and leave room for new processes.
        let mut need = 0;
        if !call(std::ptr::null_mut(), &mut need) {
            return false;
        }
        raw.resize(need + 64 * kinfo::SIZE, 0);
    }
    false
}

fn rusage(pid: i32) -> Option<RusageV6> {
    let mut u: RusageV6 = unsafe { zeroed() };
    (unsafe { libc::proc_pid_rusage(pid, RUSAGE_INFO_V6, (&raw mut u).cast()) } == 0).then_some(u)
}

fn pid_path(pid: i32) -> Option<PathBuf> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| PathBuf::from(OsStr::from_bytes(&buf[..n as usize])))
}

/// For the rare process whose executable has no readable path.
fn pathless_name(k: &Kinfo) -> String {
    if k.pid == 0 {
        return "kernel_task".into();
    }
    let mut buf = [0u8; 64];
    let n = unsafe { libc::proc_name(k.pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    let bytes = if n > 0 { &buf[..n as usize] } else { &k.comm[..] };
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

type ResponsibleFn = unsafe extern "C" fn(libc::pid_t) -> libc::pid_t;

/// Private symbol, so it may be missing one day; grouping then uses paths alone.
fn responsible_fn() -> Option<ResponsibleFn> {
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_get_pid_responsible_for_pid".as_ptr()) };
    (!p.is_null()).then(|| unsafe { transmute::<*mut c_void, ResponsibleFn>(p) })
}

#[derive(Clone, Copy)]
struct Clock {
    numer: u64,
    denom: u64,
}

#[allow(deprecated)] // libc points to the mach2 crate; two calls do not justify a dependency
impl Clock {
    fn new() -> Self {
        let mut t = libc::mach_timebase_info { numer: 0, denom: 0 };
        unsafe { libc::mach_timebase_info(&mut t) };
        Self { numer: u64::from(t.numer.max(1)), denom: u64::from(t.denom.max(1)) }
    }
    fn ns(self, ticks: u64) -> u64 {
        (u128::from(ticks) * u128::from(self.numer) / u128::from(self.denom)) as u64
    }
    fn now(self) -> u64 {
        self.ns(unsafe { libc::mach_absolute_time() })
    }
}

// ---------------------------------------------------------------- rates

/// One reading of a process' running counters.
#[derive(Clone, Copy, Debug)]
struct Meter {
    /// Tells a recycled pid from the process that had it before.
    start: u64,
    at_ns: u64,
    cpu_ns: u64,
    energy_nj: u64,
}

/// (CPU percent of one core, milliwatts) between two readings of the same process.
fn rates(before: Option<Meter>, now: &Meter) -> Option<(f64, f64)> {
    let b = before.filter(|b| b.start == now.start)?;
    let ns = now.at_ns.checked_sub(b.at_ns).filter(|n| *n > 0)? as f64;
    let cpu = now.cpu_ns.checked_sub(b.cpu_ns)? as f64;
    let energy = now.energy_nj.checked_sub(b.energy_nj)? as f64;
    Some((100.0 * cpu / ns, 1000.0 * energy / ns)) // nJ/ns = W
}

// ---------------------------------------------------------------- grouping

/// What all members of a group share.
struct GroupInfo {
    key: String,
    name: String,
    bundle_path: Option<PathBuf>,
    bundle_id: Option<String>,
    main_exe: Option<PathBuf>,
}

/// "/A/Outer.app/Contents/X/Inner.app/Contents/MacOS/i" gives "/A/Outer.app".
fn outermost_app(path: &Path) -> Option<&Path> {
    let b = path.as_os_str().as_bytes();
    let dot = (1..b.len().saturating_sub(4))
        .find(|&i| b[i - 1] != b'/' && b[i..i + 5].eq_ignore_ascii_case(b".app/"))?;
    Some(Path::new(OsStr::from_bytes(&b[..dot + 4])))
}

/// A process inside an app belongs to that app, whoever launched it. Only a process
/// outside any app goes to the app macOS holds responsible for it.
fn owning_app<'a>(own: Option<&'a Path>, responsible: Option<&'a Path>) -> Option<&'a Path> {
    own.and_then(outermost_app).or_else(|| responsible.and_then(outermost_app))
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

fn app_info(path: &Path) -> GroupInfo {
    // This is a plain thread: without a pool, anything CoreFoundation autoreleases would leak.
    let (name, bundle_id, main_exe) = objc2::rc::autoreleasepool(|_| {
        let Some(bundle) = CFURL::from_directory_path(path).and_then(|u| CFBundle::new(None, Some(&u))) else {
            return (None, None, None);
        };
        let text = |key: &'static str| {
            let value = bundle.value_for_info_dictionary_key(Some(&CFString::from_static_str(key)))?;
            let s = value.downcast_ref::<CFString>()?.to_string();
            (!s.trim().is_empty()).then_some(s)
        };
        let name = text("CFBundleDisplayName").or_else(|| text("CFBundleName"));
        let id = bundle.identifier().map(|s| s.to_string());
        (name, id, bundle.executable_url().and_then(|u| u.to_file_path()))
    });
    let stem = || path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    GroupInfo {
        key: path.to_string_lossy().into_owned(),
        name: name.unwrap_or_else(stem),
        bundle_path: Some(path.to_path_buf()),
        bundle_id,
        main_exe,
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    a.as_os_str().as_bytes().eq_ignore_ascii_case(b.as_os_str().as_bytes())
}

// ---------------------------------------------------------------- ps and top

#[derive(Debug, PartialEq)]
struct Row {
    pid: i32,
    /// Total CPU time. None when the tool only gives whole hours, which is useless for a rate.
    cpu_ns: Option<u64>,
    mem: Option<u64>,
}

struct Reading {
    /// When the tool was launched and when its output was complete.
    began_ns: u64,
    at_ns: u64,
    rows: Vec<Row>,
}

/// "0:00.01", "927:44.11", "15:27:10" as nanoseconds.
fn parse_time(s: &str) -> Option<u64> {
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    if !whole.contains(':') || fraction.len() > 9 {
        return None;
    }
    let digits = |p: &str| -> Option<u64> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) { None } else { p.parse().ok() }
    };
    let mut seconds = 0u64;
    for part in whole.split(':') {
        seconds = seconds.checked_mul(60)?.checked_add(digits(part)?)?;
    }
    let below = if fraction.is_empty() { 0 } else { digits(fraction)? * 10u64.pow(9 - fraction.len() as u32) };
    seconds.checked_mul(1_000_000_000)?.checked_add(below)
}

/// "5072K", "1276M+", "2G-", "0B" as bytes.
fn parse_mem(s: &str) -> Option<u64> {
    let s = s.trim_end_matches(['+', '-']);
    let shift = match s.bytes().last()? {
        b'0'..=b'9' => return s.parse().ok(),
        b'B' => 0,
        b'K' => 10,
        b'M' => 20,
        b'G' => 30,
        b'T' => 40,
        _ => return None,
    };
    let number = &s[..s.len() - 1];
    if !number.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    number.parse::<f64>().ok().map(|n| (n * (1u64 << shift) as f64) as u64)
}

/// "pid time [mem]", in the column order both tools are asked for.
fn parse_row(line: &str) -> Option<Row> {
    let mut words = line.split_ascii_whitespace();
    let pid = words.next()?.parse::<i32>().ok().filter(|p| *p >= 0)?;
    let time = words.next()?;
    let mut mem = words.next();
    // From 100 hours on, top prints "123 hrs".
    if mem == Some("hrs") {
        mem = words.next();
    }
    Some(Row { pid, cpu_ns: parse_time(time), mem: mem.and_then(parse_mem) })
}

fn parse_ps(text: &str) -> Vec<Row> {
    text.lines().filter_map(parse_row).collect()
}

fn parse_top(text: &str) -> Vec<Row> {
    // Machine-wide lines come before the table.
    text.lines().skip_while(|l| !l.trim_start().starts_with("PID")).skip(1).filter_map(parse_row).collect()
}

struct ToolSpec {
    program: &'static str,
    args: &'static [&'static str],
    parse: fn(&str) -> Vec<Row>,
    every: Duration,
    timeout: Duration,
    /// Older numbers than this are dropped instead of shown.
    keep_ns: u64,
}

static PS: ToolSpec = ToolSpec {
    program: "/bin/ps",
    args: &["-axo", "pid=,time="],
    parse: parse_ps,
    every: Duration::from_secs(10),
    timeout: Duration::from_secs(5),
    keep_ns: 60_000_000_000,
};
static TOP: ToolSpec = ToolSpec {
    program: "/usr/bin/top",
    args: &["-l", "1", "-stats", "pid,time,mem"],
    parse: parse_top,
    every: Duration::from_secs(60),
    timeout: Duration::from_secs(20),
    keep_ns: 300_000_000_000,
};

/// Runs one command-line tool now and then on a short-lived thread. Never two at once.
struct Tool {
    spec: &'static ToolSpec,
    job: Option<(JoinHandle<()>, Receiver<Reading>)>,
    next: Option<Instant>,
    last_ok_ns: Option<u64>,
}

impl Tool {
    fn new(spec: &'static ToolSpec) -> Self {
        Self { spec, job: None, next: None, last_ok_ns: None }
    }

    /// A finished reading, if there is a new one. Never blocks.
    fn take(&mut self) -> Option<Reading> {
        let (thread, rx) = self.job.as_ref()?;
        let finished = thread.is_finished();
        let reading = rx.try_recv().ok();
        if finished {
            self.job = None;
        }
        if let Some(r) = &reading {
            self.last_ok_ns = Some(r.at_ns);
        }
        reading
    }

    fn start_if_due(&mut self, at: Instant, clock: Clock) {
        if self.job.is_some() || self.next.is_some_and(|n| at + SLACK < n) {
            return;
        }
        self.next = Some(at + self.spec.every);
        let spec = self.spec;
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("system-tool".into()).stack_size(128 * 1024).spawn(move || {
            let began_ns = clock.now();
            let Ok(mut child) = Command::new(spec.program)
                .args(spec.args)
                .env("LC_ALL", "C") // decimal points, whatever the user's region
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };
            let text = child.stdout.take().and_then(|out| read_until(out, Instant::now() + spec.timeout));
            let at_ns = clock.now();
            // Deliver first: only this thread may wait for a child that will not go away.
            if let Some(text) = text {
                let rows = (spec.parse)(&text);
                if !rows.is_empty() {
                    let _ = tx.send(Reading { began_ns, at_ns, rows });
                }
            }
            reap(&mut child);
        });
        self.job = thread.ok().map(|t| (t, rx));
    }

    fn stale(&self, now_ns: u64) -> bool {
        self.last_ok_ns.is_none_or(|t| now_ns.saturating_sub(t) > self.spec.keep_ns)
    }
}

/// Everything up to end of file, or None on error or when the deadline passes.
fn read_until(mut out: ChildStdout, deadline: Instant) -> Option<String> {
    let mut data = Vec::with_capacity(16 * 1024);
    let mut chunk = [0u8; 8192];
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let mut p = libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        match unsafe { libc::poll(&mut p, 1, left.as_millis() as c_int + 1) } {
            0 => return None,
            n if n < 0 => {
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    return None;
                }
            }
            _ => match out.read(&mut chunk) {
                Ok(0) => return Some(String::from_utf8_lossy(&data).into_owned()),
                Ok(n) => data.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            },
        }
    }
}

/// The child has closed its output or run out of time, so it is only ever ended after its work.
fn reap(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

// ---------------------------------------------------------------- sampler

struct Entry {
    round: u64,
    first_seen_ns: u64,
    start_us: u64,
    comm: [u8; kinfo::COMM_LEN],
    ppid: i32,
    uid: u32,
    name: String,
    path: Option<PathBuf>,
    group: Arc<GroupInfo>,

    direct: bool,
    meter: Option<Meter>,
    cpu: Option<f64>,
    energy: Option<f64>,
    mem: Option<u64>,

    /// The same from ps and top, for processes that cannot be read directly.
    tool_meter: Option<Meter>,
    tool_cpu: Option<f64>,
    tool_mem: Option<u64>,
}

pub struct ProcSampler {
    clock: Clock,
    responsible: Option<ResponsibleFn>,
    round: u64,
    raw: Vec<u8>,
    list: Vec<Kinfo>,
    entries: HashMap<i32, Entry>,
    /// By group key. Entries nobody uses any more are dropped.
    groups: HashMap<String, Arc<GroupInfo>>,
    ps: Tool,
    top: Tool,
}

impl Default for ProcSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcSampler {
    pub fn new() -> Self {
        Self {
            clock: Clock::new(),
            responsible: responsible_fn(),
            round: 0,
            raw: Vec::new(),
            list: Vec::new(),
            entries: HashMap::new(),
            groups: HashMap::new(),
            ps: Tool::new(&PS),
            top: Tool::new(&TOP),
        }
    }

    pub fn sample(&mut self, at: Instant) -> Vec<Group> {
        if !list_processes(&mut self.raw, &mut self.list) {
            return Vec::new();
        }
        self.round += 1;
        let wall_us = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
        for i in 0..self.list.len() {
            let k = self.list[i];
            if !k.zombie {
                self.refresh(&k, wall_us);
            }
        }
        let (round, before) = (self.round, self.entries.len());
        self.entries.retain(|_, e| e.round == round);
        if self.entries.len() != before {
            self.groups.retain(|_, g| Arc::strong_count(g) > 1);
        }

        self.apply_tools(at);
        // After the walk, so every process a tool reports on is already known to be alive.
        self.ps.start_if_due(at, self.clock);
        self.top.start_if_due(at, self.clock);
        self.collect()
    }

    fn refresh(&mut self, k: &Kinfo, wall_us: u64) {
        // Same pid and start time means same process; anything else is a recycled pid.
        let mut entry = self.entries.remove(&k.pid).filter(|e| e.start_us == k.start_us);
        match &mut entry {
            Some(e) => {
                let young = wall_us.saturating_sub(k.start_us) < YOUNG_US;
                if e.comm != k.comm || (young && pid_path(k.pid) != e.path) {
                    // It ran exec: same process and counters, different program.
                    (e.name, e.path, e.group) = self.identify(k);
                    e.comm = k.comm;
                }
            }
            None => {
                let (name, path, group) = self.identify(k);
                entry = Some(Entry {
                    round: 0,
                    first_seen_ns: self.clock.now(),
                    start_us: k.start_us,
                    comm: k.comm,
                    ppid: k.ppid,
                    uid: k.uid,
                    name,
                    path,
                    group,
                    direct: false,
                    meter: None,
                    cpu: None,
                    energy: None,
                    mem: None,
                    tool_meter: None,
                    tool_cpu: None,
                    tool_mem: None,
                });
            }
        }
        let Some(mut e) = entry else { return };
        e.round = self.round;
        e.ppid = k.ppid;
        e.uid = k.uid;
        match rusage(k.pid) {
            Some(u) => {
                let now = Meter {
                    start: u.v4.ri_proc_start_abstime,
                    at_ns: self.clock.now(),
                    cpu_ns: self.clock.ns(u.v4.ri_user_time.saturating_add(u.v4.ri_system_time)),
                    energy_nj: u.ri_energy_nj,
                };
                e.direct = true;
                e.mem = Some(u.v4.ri_phys_footprint);
                let too_soon = e
                    .meter
                    .is_some_and(|m| m.start == now.start && now.at_ns.saturating_sub(m.at_ns) < MIN_GAP_NS);
                if !too_soon {
                    (e.cpu, e.energy) = rates(e.meter, &now).unzip();
                    e.meter = Some(now);
                }
            }
            None => {
                e.direct = false;
                e.meter = None;
            }
        }
        self.entries.insert(k.pid, e);
    }

    /// The slow facts: looked up once per process, and again after exec.
    fn identify(&mut self, k: &Kinfo) -> (String, Option<PathBuf>, Arc<GroupInfo>) {
        let path = if k.pid == 0 { None } else { pid_path(k.pid) };
        let name = path.as_deref().and_then(file_name).unwrap_or_else(|| pathless_name(k));
        let responsible = if path.as_deref().and_then(outermost_app).is_some() {
            None
        } else {
            self.responsible_path(k)
        };
        let group = match owning_app(path.as_deref(), responsible.as_deref()) {
            Some(app) => {
                let key = app.to_string_lossy();
                match self.groups.get(key.as_ref()) {
                    Some(g) => g.clone(),
                    None => {
                        let g = Arc::new(app_info(app));
                        self.groups.insert(g.key.clone(), g.clone());
                        g
                    }
                }
            }
            None => {
                let key = match &path {
                    Some(p) => format!("exe:{}", p.display()),
                    None => format!("exe:{name}"),
                };
                self.groups
                    .entry(key)
                    .or_insert_with_key(|key| {
                        Arc::new(GroupInfo {
                            key: key.clone(),
                            name: name.clone(),
                            bundle_path: None,
                            bundle_id: None,
                            main_exe: None,
                        })
                    })
                    .clone()
            }
        };
        (name, path, group)
    }

    fn responsible_path(&self, k: &Kinfo) -> Option<PathBuf> {
        if k.pid == 0 {
            return None;
        }
        let pid = unsafe { self.responsible?(k.pid) };
        if pid <= 0 || pid == k.pid {
            return None;
        }
        // The app may have quit and its pid been reused. The real one started before its
        // helper; two seconds allow for small clock corrections.
        let owner = self.list.iter().find(|o| o.pid == pid)?;
        (owner.start_us <= k.start_us.saturating_add(2_000_000)).then(|| pid_path(pid))?
    }

    fn apply_tools(&mut self, at: Instant) {
        if let Some(r) = self.ps.take() {
            let mut longest_gap: Option<u64> = None;
            for row in &r.rows {
                // pid 0 is top's; ps does not list it today.
                if let Some(e) = self.entries.get_mut(&row.pid).filter(|e| row.pid != 0 && e.matches(&r)) {
                    longest_gap = longest_gap.max(e.tool_meter.map(|m| r.at_ns.saturating_sub(m.at_ns)));
                    e.apply_time(row, r.at_ns);
                }
            }
            if longest_gap.is_none_or(|gap| gap > PS_LONG_GAP_NS) {
                self.ps.next = Some(at + PS_FOLLOW_UP);
            }
        }
        if let Some(r) = self.top.take() {
            for row in &r.rows {
                if let Some(e) = self.entries.get_mut(&row.pid).filter(|e| e.matches(&r)) {
                    e.tool_mem = row.mem;
                    if row.pid == 0 {
                        e.apply_time(row, r.at_ns);
                    }
                }
            }
        }
        let now = self.clock.now();
        let (ps_stale, top_stale) = (self.ps.stale(now), self.top.stale(now));
        if ps_stale || top_stale {
            for (pid, e) in &mut self.entries {
                let cpu_stale = if *pid == 0 { top_stale } else { ps_stale };
                if cpu_stale {
                    e.tool_cpu = None;
                }
                if top_stale {
                    e.tool_mem = None;
                }
            }
        }
    }

    fn collect(&self) -> Vec<Group> {
        let mut out: Vec<Group> = Vec::with_capacity(self.groups.len());
        // Rank of the best main process so far, parallel to `out`.
        let mut main: Vec<Option<(bool, u64)>> = Vec::with_capacity(self.groups.len());
        let mut index: HashMap<*const GroupInfo, usize> = HashMap::with_capacity(self.groups.len());
        for (&pid, e) in &self.entries {
            let i = *index.entry(Arc::as_ptr(&e.group)).or_insert_with(|| {
                out.push(Group {
                    key: e.group.key.clone(),
                    name: e.group.name.clone(),
                    bundle_path: e.group.bundle_path.clone(),
                    bundle_id: e.group.bundle_id.clone(),
                    main_pid: None,
                    procs: Vec::new(),
                    cpu_percent: None,
                    mem_bytes: None,
                    cpu_energy_mw: None,
                    energy_partial: false,
                });
                main.push(None);
                out.len() - 1
            });
            if let (Some(exe), Some(path)) = (&e.group.main_exe, &e.path)
                && same_file(exe, path)
            {
                // Some apps run their main program again as a helper. The real one is
                // launched by launchd (pid 1); failing that, take the oldest.
                let rank = (e.ppid != 1, e.start_us);
                if main[i].is_none_or(|best| rank < best) {
                    main[i] = Some(rank);
                    out[i].main_pid = Some(pid);
                }
            }
            add(&mut out[i], e.to_proc(pid));
        }
        for g in &mut out {
            g.procs.sort_unstable_by_key(|p| p.pid);
        }
        out
    }
}

impl Entry {
    /// The entry was known before the tool ran and is alive now, so the row is about this process.
    fn matches(&self, r: &Reading) -> bool {
        !self.direct && self.first_seen_ns < r.began_ns
    }

    fn apply_time(&mut self, row: &Row, at_ns: u64) {
        let now = row.cpu_ns.map(|cpu_ns| Meter { start: self.start_us, at_ns, cpu_ns, energy_nj: 0 });
        self.tool_cpu = now.and_then(|n| rates(self.tool_meter, &n)).map(|(cpu, _)| cpu);
        self.tool_meter = now;
    }

    fn to_proc(&self, pid: i32) -> Proc {
        let (source, cpu_percent, mem_bytes, cpu_energy_mw) = if self.direct {
            (Source::Direct, self.cpu, self.mem, self.energy)
        } else {
            (Source::SystemTool, self.tool_cpu, self.tool_mem, None)
        };
        Proc {
            pid,
            ppid: self.ppid,
            uid: self.uid,
            name: self.name.clone(),
            path: self.path.clone(),
            source,
            cpu_percent,
            mem_bytes,
            cpu_energy_mw,
        }
    }
}

/// Adds a process and its known values to a group.
fn add(g: &mut Group, p: Proc) {
    if let Some(v) = p.cpu_percent {
        *g.cpu_percent.get_or_insert(0.0) += v;
    }
    if let Some(v) = p.mem_bytes {
        *g.mem_bytes.get_or_insert(0) += v;
    }
    match p.cpu_energy_mw {
        Some(v) => *g.cpu_energy_mw.get_or_insert(0.0) += v,
        None => g.energy_partial = true,
    }
    g.procs.push(p);
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    #[test]
    fn times() {
        assert_eq!(parse_time("0:00.01"), Some(S / 100));
        assert_eq!(parse_time("00:03.72"), Some(372 * S / 100));
        assert_eq!(parse_time("927:44.11"), Some((927 * 60 + 44) * S + 11 * S / 100));
        assert_eq!(parse_time("15:27:10"), Some((15 * 3600 + 27 * 60 + 10) * S));
        for bad in ["", "123", "hrs", "1:", ":1", "1:-2", "1-02:03:04", "a:b", "1:02.x"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn memory() {
        assert_eq!(parse_mem("5072K"), Some(5072 << 10));
        assert_eq!(parse_mem("1276M"), Some(1276 << 20));
        assert_eq!(parse_mem("1276M+"), Some(1276 << 20));
        assert_eq!(parse_mem("2G-"), Some(2 << 30));
        assert_eq!(parse_mem("1.5G"), Some(3 << 29));
        assert_eq!(parse_mem("0B"), Some(0));
        assert_eq!(parse_mem("512"), Some(512));
        for bad in ["", "+", "K", "N/A", "-5K", "infG"] {
            assert_eq!(parse_mem(bad), None, "{bad}");
        }
    }

    #[test]
    fn ps_output() {
        let rows = parse_ps("    1  90:14.68\n  398 927:44.11\n\n");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1], Row { pid: 398, cpu_ns: Some(55_664 * S + 11 * S / 100), mem: None });
    }

    #[test]
    fn top_output() {
        let text = "Processes: 587 total\n2026/12/27 14:33:34\nLoad Avg: 2.54\n\n\
                    PID    TIME     MEM  \n99596  00:03.72 5072K+\n88     123 hrs  800M \n0      10:48:12 1276M\n";
        let rows = parse_top(text);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], Row { pid: 99596, cpu_ns: Some(372 * S / 100), mem: Some(5072 << 10) });
        assert_eq!(rows[1], Row { pid: 88, cpu_ns: None, mem: Some(800 << 20) });
        assert_eq!(rows[2], Row { pid: 0, cpu_ns: Some(38_892 * S), mem: Some(1276 << 20) });
        assert!(parse_top("no table here\n1 00:01.00 5K\n").is_empty());
    }

    #[test]
    fn outermost_bundle() {
        let app = |p: &'static str| outermost_app(Path::new(p)).and_then(Path::to_str);
        assert_eq!(app("/Applications/A.app/Contents/MacOS/A"), Some("/Applications/A.app"));
        assert_eq!(
            app("/Applications/A.app/Contents/Frameworks/A Helper.app/Contents/MacOS/A Helper"),
            Some("/Applications/A.app")
        );
        assert_eq!(
            app("/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock"),
            Some("/System/Library/CoreServices/Dock.app")
        );
        for none in ["/bin/zsh", "/tmp/odd.app", "/opt/x.apple/run", "/opt/.app/run", "", "x"] {
            assert_eq!(app(none), None, "{none}");
        }
    }

    #[test]
    fn own_app_wins_over_responsible_app() {
        let terminal = Path::new("/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal");
        let notes = Path::new("/System/Applications/Notes.app/Contents/MacOS/Notes");
        let zsh = Path::new("/bin/zsh");
        assert_eq!(owning_app(Some(notes), Some(terminal)), Some(Path::new("/System/Applications/Notes.app")));
        assert_eq!(
            owning_app(Some(zsh), Some(terminal)),
            Some(Path::new("/System/Applications/Utilities/Terminal.app"))
        );
        assert_eq!(owning_app(Some(zsh), Some(Path::new("/usr/libexec/x"))), None);
        assert_eq!(owning_app(Some(zsh), None), None);
    }

    #[test]
    fn rates_over_true_elapsed_time() {
        let a = Meter { start: 7, at_ns: 0, cpu_ns: 5 * S, energy_nj: 0 };
        let b = Meter { start: 7, at_ns: 2 * S, cpu_ns: 6 * S, energy_nj: 3 * S };
        assert_eq!(rates(Some(a), &b), Some((50.0, 1500.0)));
        assert_eq!(rates(None, &b), None);
        assert_eq!(rates(Some(b), &b), None);
    }

    #[test]
    fn recycled_pid_makes_no_spike() {
        let old = Meter { start: 7, at_ns: 0, cpu_ns: 5, energy_nj: 0 };
        let new = Meter { start: 8, at_ns: S, cpu_ns: 900 * S, energy_nj: 900 * S };
        assert_eq!(rates(Some(old), &new), None);
        // A counter that went backwards is no reading either.
        let back = Meter { start: 7, at_ns: S, cpu_ns: 4, energy_nj: 0 };
        assert_eq!(rates(Some(old), &back), None);
    }

    #[test]
    fn hung_tool_is_ended() {
        let mut child = Command::new("/bin/sleep").arg("30").stdout(Stdio::piped()).spawn().unwrap();
        let began = Instant::now();
        let out = child.stdout.take().unwrap();
        assert_eq!(read_until(out, began + Duration::from_millis(100)), None);
        reap(&mut child);
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn finds_this_test_process() {
        let mut s = ProcSampler::new();
        let groups = s.sample(Instant::now());
        let me = std::process::id() as i32;
        let p = groups.iter().flat_map(|g| &g.procs).find(|p| p.pid == me).expect("own process");
        assert_eq!(p.source, Source::Direct);
        assert_eq!(p.uid, unsafe { libc::getuid() });
        let real = |p: PathBuf| p.canonicalize().ok();
        assert_eq!(p.path.clone().and_then(real), std::env::current_exe().ok().and_then(real));
        assert!(p.mem_bytes.is_some_and(|m| m > 0));
        assert!(p.cpu_percent.is_none() && p.cpu_energy_mw.is_none());
        assert!(groups.iter().flat_map(|g| &g.procs).any(|p| p.pid == 0 && p.name == "kernel_task"));
        // Let the children this sample started end before the test process does.
        for tool in [&mut s.ps, &mut s.top] {
            if let Some((thread, _)) = tool.job.take() {
                thread.join().unwrap();
            }
        }
    }
}
