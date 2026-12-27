//! How much of the Claude and Codex limits is used. Penline asks the tools already on the Mac and
//! never touches a login: `claude -p /usage` (no tokens used) and `codex app-server` (one question).
//! Slow: call from a background thread.
use std::{
    io::{BufRead, BufReader, Write}, os::unix::process::CommandExt, path::{Path, PathBuf},
    process::{Command, Stdio}, sync::mpsc, time::{Duration, Instant},
};

/// One limit: percent used, and when it starts over: "10:40pm" for the five hours, "Dec 29 at 6am" for the week.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit { pub used: f64, pub resets: Option<String> }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limits { pub five_hours: Option<Limit>, pub week: Option<Limit> }

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Side {
    /// Not on this Mac, not signed in, or a plan without limits. Not shown.
    #[default]
    Absent,
    Checking,
    Known(Limits),
    /// Worked before, not now.
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage { pub claude: Side, pub codex: Side }

impl Usage {
    /// The ones to show, with their names.
    pub fn shown(&self) -> impl Iterator<Item = (&'static str, &Side)> {
        [("Claude", &self.claude), ("Codex", &self.codex)].into_iter().filter(|(_, s)| **s != Side::Absent)
    }

    /// Before the answers are in. What is already known stays, unless it is `old`.
    pub fn checking(&self, old: bool) -> Self {
        let next = |now: &Side, found: bool| match now {
            _ if !found => Side::Absent,
            Side::Known(_) | Side::Failed if !old => now.clone(),
            _ => Side::Checking,
        };
        Self { claude: next(&self.claude, claude_tool().is_some()), codex: next(&self.codex, codex_tool().is_some()) }
    }

    /// Takes over new answers.
    pub fn answered(&self, claude: Option<Limits>, codex: Option<Limits>) -> Self {
        let next = |now: &Side, new: Option<Limits>| match (now, new) {
            (_, Some(l)) => Side::Known(l),
            (Side::Known(_) | Side::Failed, None) => Side::Failed,
            _ => Side::Absent,
        };
        Self { claude: next(&self.claude, claude), codex: next(&self.codex, codex) }
    }
}

/// One after the other, so that both never take memory at the same time.
pub fn read() -> (Option<Limits>, Option<Limits>) {
    let claude = claude_tool().and_then(|tool| {
        let args = ["-p", "/usage", "--output-format", "text", "--no-session-persistence", "--strict-mcp-config", "--setting-sources", ""];
        let mut text = String::new();
        ask(&tool, &args, &[], Duration::from_secs(30), |line| { text += line; text.push('\n'); false });
        parse_claude(&text)
    });
    let codex = codex_tool().and_then(|tool| {
        let hello = concat!(r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"penline","version":""#, env!("CARGO_PKG_VERSION"), r#""}}}"#);
        let questions = [hello, r#"{"method":"initialized"}"#, r#"{"id":2,"method":"account/rateLimits/read"}"#];
        let mut limits = None;
        ask(&tool, &["app-server"], &questions, Duration::from_secs(20), |line| {
            if !line.contains("\"rateLimits\"") { return false; }
            limits = parse_codex(line, local_time);
            true
        });
        limits
    });
    (claude, codex)
}

fn first_tool(places: &[&str]) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    places.iter().map(|p| p.strip_prefix("~/").map_or_else(|| PathBuf::from(p), |rest| home.join(rest))).find(|p| p.is_file())
}

fn claude_tool() -> Option<PathBuf> {
    first_tool(&["~/.local/bin/claude", "~/.claude/local/claude", "/opt/homebrew/bin/claude", "/usr/local/bin/claude"])
}

fn codex_tool() -> Option<PathBuf> {
    first_tool(&["/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex", "/Applications/Codex.app/Contents/Resources/codex",
        "~/.local/bin/codex", "/opt/homebrew/bin/codex", "/usr/local/bin/codex"])
}

/// Runs a tool, writes `questions` to it and hands over its lines until `done` says so, it ends or time is up.
/// The tool and anything it started are gone afterwards.
fn ask(tool: &Path, args: &[&str], questions: &[&str], limit: Duration, mut done: impl FnMut(&str) -> bool) {
    let folder = tool.parent().unwrap_or(Path::new("/")).display().to_string();
    let child = Command::new(tool).args(args)
        // An app opened from Finder has a short PATH, and some installs need node from the same folder.
        .env("PATH", format!("{folder}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"))
        .env("DISABLE_AUTOUPDATER", "1")
        .current_dir(std::env::temp_dir())
        .stdin(if questions.is_empty() { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped()).stderr(Stdio::null())
        .process_group(0)
        .spawn();
    let Ok(mut child) = child else { return };
    // Kept open until the end: a closed input would tell the tool to stop.
    let mut input = child.stdin.take();
    if let Some(i) = &mut input {
        for q in questions { let _ = writeln!(i, "{q}"); }
        let _ = i.flush();
    }
    let (send, lines) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) { if send.send(line).is_err() { break; } }
        });
    }
    let start = Instant::now();
    while let Ok(line) = lines.recv_timeout(limit.saturating_sub(start.elapsed())) { if done(&line) { break; } }
    drop(input);
    if let Ok(group) = i32::try_from(child.id()) {
        // SAFETY: plain system call. The group is the child's own, and the child is not reaped yet.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    let _ = child.wait();
}

/// Reads lines such as "Current session: 26% used · 3h 29m of 5h · resets Dec 27 at 10:40pm (Asia/Dubai)".
fn parse_claude(text: &str) -> Option<Limits> {
    let find = |start: &str, clock_only: bool| {
        let rest = text.lines().find_map(|l| l.trim().strip_prefix(start))?;
        let used = rest.split('%').next()?.trim().parse().ok().filter(|p: &f64| (0.0..=1000.0).contains(p))?;
        let resets = rest.split("resets ").nth(1).map(|r| {
            let r = r.split(" (").next().unwrap_or(r).trim();
            // At most five hours away, so the day says nothing.
            r.split_once(" at ").filter(|_| clock_only).map_or(r, |(_, clock)| clock).to_string()
        }).filter(|r| !r.is_empty() && r.len() < 30);
        Some(Limit { used, resets })
    };
    let limits = Limits { five_hours: find("Current session:", true), week: find("Current week (all models):", false) };
    (limits != Limits::default()).then_some(limits)
}

/// Reads "rateLimits":{"primary":{"usedPercent":4,"windowDurationMins":300,"resetsAt":1798409379},"secondary":{...}}.
fn parse_codex(line: &str, time: impl Fn(i64, bool) -> Option<String>) -> Option<Limits> {
    let limits = line.split("\"rateLimits\"").nth(1)?;
    let mut found = Limits::default();
    for name in ["\"primary\"", "\"secondary\""] {
        let Some(rest) = limits.split(name).nth(1).map(|r| r.trim_start_matches([':', ' '])) else { continue };
        let Some(object) = rest.strip_prefix('{').and_then(|r| r.split('}').next()) else { continue };
        let number = |key: &str| -> Option<f64> {
            object.split(&format!("\"{key}\"")).nth(1)?.trim_start_matches([':', ' ']).split(',').next()?.trim().parse().ok()
        };
        let (Some(used), Some(minutes)) = (number("usedPercent"), number("windowDurationMins")) else { continue };
        // By length, not by name: some plans have only a weekly limit.
        let short = minutes <= 24.0 * 60.0;
        let limit = Some(Limit { used, resets: number("resetsAt").and_then(|t| time(t as i64, short)) });
        if short { found.five_hours = limit } else { found.week = limit }
    }
    (found != Limits::default()).then_some(found)
}

fn format_time(seconds: i64, format: &std::ffi::CStr) -> Option<String> {
    let mut buffer = [0u8; 64];
    // SAFETY: both structs and the buffer live through the calls; strftime is told the buffer's size.
    let n = unsafe {
        let mut parts: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut parts).is_null() { return None; }
        libc::strftime(buffer.as_mut_ptr().cast(), buffer.len(), format.as_ptr(), &parts)
    };
    Some(String::from_utf8_lossy(&buffer[..n]).into_owned())
}

/// "10:40pm" or "Dec 29 at 6am", the way Claude writes it.
fn local_time(seconds: i64, clock_only: bool) -> Option<String> {
    let clock = format_time(seconds, c"%-I:%M%p")?.to_lowercase().replace(":00", "");
    if clock_only { return Some(clock); }
    Some(format!("{} at {clock}", format_time(seconds, c"%b %-d")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(used: f64, resets: &str) -> Option<Limit> { Some(Limit { used, resets: Some(resets.into()) }) }

    #[test]
    fn claude_answer() {
        let text = "You are currently using your subscription\n\nCurrent session: 26% used · 3h 29m of 5h · resets Dec 27 at 10:40pm (Asia/Dubai)\n\
            Current week (all models): 16% used · day 6 of 7 · resets Dec 29 at 6am (Asia/Dubai)\nCurrent week (Fable): 0% used · resets Dec 29 at 6am (Asia/Dubai)\n  68%  Start fresh";
        let l = parse_claude(text).unwrap();
        assert_eq!(l.five_hours, limit(26.0, "10:40pm"));
        assert_eq!(l.week, limit(16.0, "Dec 29 at 6am"));
    }

    #[test]
    fn claude_without_limits_is_not_guessed() {
        for text in ["", "Please run /login", "Current session: unknown", "Total cost: $0.10"] { assert_eq!(parse_claude(text), None, "{text}"); }
    }

    #[test]
    fn codex_answer() {
        let time = |t: i64, _: bool| Some(t.to_string());
        let line = r#"{"id":2,"result":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":7,"windowDurationMins":300,"resetsAt":11},"secondary":{"usedPercent": 4,"windowDurationMins": 10080,"resetsAt": 22}}}}"#;
        assert_eq!(parse_codex(line, time), Some(Limits { five_hours: limit(7.0, "11"), week: limit(4.0, "22") }));
        let weekly = r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":9,"windowDurationMins":10080,"resetsAt":null},"secondary":null}}}"#;
        assert_eq!(parse_codex(weekly, time), Some(Limits { five_hours: None, week: Some(Limit { used: 9.0, resets: None }) }));
        assert_eq!(parse_codex(r#"{"id":2,"error":{"message":"not signed in"}}"#, time), None);
    }

    #[test]
    fn only_what_is_there_is_shown() {
        let none = Usage::default();
        assert_eq!(none.shown().count(), 0);
        let asked = Usage { claude: Side::Checking, codex: Side::Absent };
        assert_eq!(asked.answered(None, None), none);
        let known = asked.answered(Some(Limits::default()), None);
        assert_eq!(known.shown().map(|(n, _)| n).collect::<Vec<_>>(), ["Claude"]);
        assert_eq!(known.answered(None, None).claude, Side::Failed);
    }

    #[test]
    fn a_silent_tool_is_stopped() {
        let start = Instant::now();
        ask(Path::new("/bin/sleep"), &["60"], &[], Duration::from_millis(300), |_| false);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// Asks the real tools: cargo test --release -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_answers() { println!("{:?}", read()); }
}
