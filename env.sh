# Source this to use the project-local Rust. Touches nothing outside this folder.
_root="${MAC_MONITOR_ROOT:-$PWD}"
export CARGO_HOME="$_root/.toolchain/cargo"
export PATH="$_root/.toolchain/rust/bin:$PATH"
export CARGO_BUILD_JOBS=1
