fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--dump") => {
            let secs = args.next().and_then(|s| s.parse().ok()).unwrap_or(2.0);
            mac_monitor::dump::run(secs);
        }
        _ => mac_monitor::ui::run(),
    }
}
