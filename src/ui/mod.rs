//! Native AppKit window. Everything here runs on the main thread.
mod ai;
mod app;
mod capture;
mod heat;
mod list;
mod look;
mod panel;
mod recorder;
mod summary;
mod theme;

pub fn run() {
    app::run();
}
