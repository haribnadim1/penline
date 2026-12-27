//! Gets a newer Penline from its GitHub releases. Runs only when the user clicks Update.
//! Uses tools that come with macOS, so there is no network library inside the app.
//! Slow: call from a background thread.
use std::{ffi::OsStr, fs, path::{Path, PathBuf}, process::{Command, Stdio}};

const LATEST: &str = "https://api.github.com/repos/haribnadim1/penline/releases/latest";
const DOWNLOADS: &str = "https://github.com/haribnadim1/penline/releases/download/";
/// For people who want to do it by hand, or when it cannot be done here.
pub const PAGE: &str = "https://github.com/haribnadim1/penline/releases/latest";
/// macOS guards apps against being changed by other apps, and sometimes by themselves.
pub const BLOCKED: &str = "macOS did not let Penline replace itself. Click Open Settings, switch Penline on, then click Update again.";
pub const PERMISSION_PAGE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AppBundles";
const BUNDLE_ID: &str = "local.macmonitor";

#[derive(Clone, Debug)]
pub struct Release { pub version: String, url: String, sha256: String }

/// "v1.2.3" or "1.2.3".
pub fn parse_version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.trim().trim_start_matches('v').split('.');
    let mut next = || parts.next()?.parse().ok();
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

/// Runs a macOS tool and gives back what it printed.
fn run<S: AsRef<OsStr>>(tool: &str, args: &[S]) -> Option<String> {
    let out = Command::new(tool).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `address` is https only, also after redirects.
fn fetch(address: &str, to: &Path, seconds: &str) -> bool {
    let options = ["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-filesize", "50000000", "--connect-timeout", "10", "-m", seconds, "-o"];
    let mut args: Vec<&OsStr> = options.iter().map(OsStr::new).collect();
    args.extend([to.as_os_str(), OsStr::new(address)]);
    run("/usr/bin/curl", &args).is_some()
}

fn plist_value(file: &Path, key: &str) -> Option<String> {
    let args = [OsStr::new("-extract"), OsStr::new(key), OsStr::new("raw"), OsStr::new("-o"), OsStr::new("-"), file.as_os_str()];
    run("/usr/bin/plutil", &args)
}

/// A private folder that goes away again.
struct Folder(PathBuf);

impl Folder {
    fn new(parent: &Path) -> Option<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let path = parent.join(format!(".penline-update-{}", std::process::id()));
        // Fails if it is already there, so nobody else's folder is used.
        fs::DirBuilder::new().mode(0o700).create(&path).ok()?;
        Some(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

pub fn latest() -> Result<Release, &'static str> {
    const ODD: &str = "GitHub's answer could not be read.";
    let folder = Folder::new(&std::env::temp_dir()).ok_or("There is no room for temporary files.")?;
    let file = folder.0.join("release.json");
    if !fetch(LATEST, &file, "20") { return Err("GitHub could not be reached. Check your internet and try again."); }
    let tag = plist_value(&file, "tag_name").ok_or(ODD)?;
    parse_version(&tag).ok_or(ODD)?;
    for i in 0..8 {
        let Some(name) = plist_value(&file, &format!("assets.{i}.name")) else { break };
        if name != "Penline.zip" { continue; }
        let url = plist_value(&file, &format!("assets.{i}.browser_download_url")).filter(|u| u.starts_with(DOWNLOADS)).ok_or(ODD)?;
        let digest = plist_value(&file, &format!("assets.{i}.digest")).ok_or(ODD)?;
        let sha256 = digest.strip_prefix("sha256:").filter(|d| d.len() == 64).ok_or(ODD)?.to_string();
        return Ok(Release { version: tag.trim_start_matches('v').to_string(), url, sha256 });
    }
    Err("The newest release has no download.")
}

/// Downloads, checks and swaps in the new app. The old one stays in place unless every check passes.
pub fn install(release: &Release, app: &Path) -> Result<(), &'static str> {
    const BROKEN: &str = "The download did not pass the checks, so nothing was changed.";
    if app.extension() != Some(OsStr::new("app")) || app.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return Err("Move Penline to the Applications folder first, then open it from there and try again.");
    }
    let parent = app.parent().ok_or(BROKEN)?;
    // Next to the app, so that the swap is a plain rename.
    let folder = Folder::new(parent).ok_or("Penline is not allowed to change the folder it is in.")?;
    let zip = folder.0.join("Penline.zip");
    if !fetch(&release.url, &zip, "180") { return Err("The download did not finish. Try again."); }

    let sum = run("/usr/bin/shasum", &[OsStr::new("-a"), OsStr::new("256"), zip.as_os_str()]).ok_or(BROKEN)?;
    if sum.split_whitespace().next() != Some(release.sha256.as_str()) { return Err(BROKEN); }
    let unpacked = folder.0.join("new");
    run("/usr/bin/ditto", &[OsStr::new("-x"), OsStr::new("-k"), zip.as_os_str(), unpacked.as_os_str()]).ok_or(BROKEN)?;
    let new = unpacked.join("Penline.app");
    run("/usr/bin/codesign", &[OsStr::new("--verify"), OsStr::new("--strict"), new.as_os_str()]).ok_or(BROKEN)?;
    let info = new.join("Contents/Info.plist");
    if plist_value(&info, "CFBundleIdentifier").as_deref() != Some(BUNDLE_ID)
        || plist_value(&info, "CFBundleShortVersionString").as_deref() != Some(release.version.as_str()) { return Err(BROKEN); }

    let old = folder.0.join("old.app");
    fs::rename(app, &old).map_err(|_| BLOCKED)?;
    if fs::rename(&new, app).is_err() {
        if fs::rename(&old, app).is_err() {
            // Keep the folder: it holds the only copy.
            std::mem::forget(folder);
            return Err("The update failed. Please download Penline again.");
        }
        return Err(BLOCKED);
    }
    Ok(())
}

/// Opens `app` as soon as this process has ended.
pub fn reopen_after_quit(app: &Path) {
    let script = r#"n=0; while kill -0 "$1" 2>/dev/null && [ $n -lt 100 ]; do sleep 0.2; n=$((n+1)); done; exec /usr/bin/open "$2""#;
    let _ = Command::new("/bin/sh").args(["-c", script, "sh"]).arg(std::process::id().to_string()).arg(app)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(parse_version("v1.10.0") > parse_version("1.9.9"));
        assert_eq!(parse_version("v1.0.1"), Some([1, 0, 1]));
        for bad in ["", "v1", "1.0", "1.0.0.0", "1.0.0-beta", "latest"] { assert_eq!(parse_version(bad), None, "{bad}"); }
    }

    #[test]
    fn only_a_real_app_is_replaced() {
        let release = Release { version: "9.9.9".into(), url: String::new(), sha256: String::new() };
        assert!(install(&release, Path::new("/tmp/mac-monitor")).is_err());
        assert!(install(&release, Path::new("/private/var/folders/x/AppTranslocation/y/d/Penline.app")).is_err());
    }

    /// Needs the internet: cargo test --release -- --ignored
    #[test]
    #[ignore]
    fn wrong_checksum_changes_nothing() {
        let folder = std::env::temp_dir().join(format!("penline-test-{}", std::process::id()));
        let app = folder.join("Penline.app");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("mark"), "old").unwrap();
        let mut release = latest().unwrap();
        release.sha256 = "0".repeat(64);
        assert!(install(&release, &app).is_err());
        assert_eq!(fs::read_to_string(app.join("mark")).unwrap(), "old");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }
}
