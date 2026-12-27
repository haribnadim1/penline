//! Decides whether the app may offer "Quit" for a group. When in doubt, the answer is no.
use crate::model::Group;
use std::path::{Component, Path};

const ESSENTIAL_IDS: &[&str] = &[
    "com.apple.finder", "com.apple.dock", "com.apple.systemuiserver", "com.apple.controlcenter",
    "com.apple.loginwindow", "com.apple.WindowManager", "com.apple.notificationcenterui", "com.apple.Spotlight",
];
const ESSENTIAL_NAMES: &[&str] = &[
    "Finder", "Dock", "SystemUIServer", "ControlCenter", "Control Center", "Control Centre", "loginwindow",
    "WindowManager", "NotificationCenter", "Notification Center", "Notification Centre", "Spotlight",
    "WindowServer", "launchd", "kernel_task",
];

const ESSENTIAL: &str = "macOS needs this to run, so it cannot be quit here.";
const NOT_AN_APP: &str = "This is a background process, not an app you opened.";
const OTHER_PLACE: &str = "This is not in a place where your apps are kept, so it is left alone.";
const NO_MAIN: &str = "The app's main process was not found.";
const OTHER_USER: &str = "This belongs to another user or to macOS.";
const OURSELVES: &str = "This is the monitor itself. Quit it from its own menu.";

/// The pid that may be asked to quit, or a plain reason why not.
/// The UI must still ask the user first, and check the pid again right before acting.
pub fn quit_check(group: &Group, own_pid: i32) -> Result<i32, &'static str> {
    if group.main_pid == Some(own_pid) || group.procs.iter().any(|p| p.pid == own_pid) {
        return Err(OURSELVES);
    }
    let named = |list: &[&str], s: &str| list.iter().any(|e| e.eq_ignore_ascii_case(s));
    if named(ESSENTIAL_NAMES, &group.name) || group.bundle_id.as_deref().is_some_and(|id| named(ESSENTIAL_IDS, id)) {
        return Err(ESSENTIAL);
    }
    let Some(bundle) = group.bundle_path.as_deref() else { return Err(NOT_AN_APP) };
    if bundle.starts_with("/System/Library") {
        return Err(ESSENTIAL);
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if !is_app_place(bundle) {
        return Err(OTHER_PLACE);
    }
    let pid = group.main_pid.ok_or(NO_MAIN)?;
    let main = group.procs.iter().find(|p| p.pid == pid).ok_or(NO_MAIN)?;
    if pid <= 1 {
        return Err(ESSENTIAL);
    }
    if main.uid != me {
        return Err(OTHER_USER);
    }
    Ok(pid)
}

fn is_app_place(bundle: &Path) -> bool {
    let plain = bundle.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    let is_app = bundle.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"));
    plain && is_app && [
        "/Applications",
        "/System/Applications",
        // Safari really lives here; /Applications/Safari.app only points to it.
        "/System/Cryptexes/App/System/Applications",
        "/System/Volumes/Preboot/Cryptexes/App/System/Applications",
        "/Users",
        "/Volumes",
        // macOS runs freshly downloaded apps from a hidden copy in here (app translocation).
        "/private/var/folders",
    ].iter().any(|root| bundle.starts_with(root))
}
