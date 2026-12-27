//! Whole-machine CPU and memory.
use crate::model::{CpuTotal, Memory, Pressure};
use std::{
    ffi::CStr,
    mem::{size_of, zeroed},
    time::{Duration, Instant},
};

/// Two readings closer than this are noise, so the previous result is returned instead.
const MIN_GAP: Duration = Duration::from_millis(250);

/// user, system, idle, nice
type Ticks = [u32; 4];

pub struct SystemSampler {
    /// Every mach_host_self() call adds a port reference, so it is called once.
    host: libc::mach_port_t,
    page: u64,
    total: u64,
    cores: u32,
    prev: Option<(Instant, Ticks)>,
    last: Option<CpuTotal>,
}

impl Default for SystemSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemSampler {
    #[allow(deprecated)] // libc points to the mach2 crate; one call does not justify a dependency
    pub fn new() -> Self {
        Self {
            host: unsafe { libc::mach_host_self() },
            page: unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64,
            total: sysctl::<u64>(c"hw.memsize").unwrap_or(0),
            cores: sysctl::<i32>(c"hw.logicalcpu").unwrap_or(0).max(0) as u32,
            prev: None,
            last: None,
        }
    }

    pub fn cpu(&mut self) -> Option<CpuTotal> {
        let now = Instant::now();
        if self.prev.is_some_and(|(at, _)| now.duration_since(at) < MIN_GAP) {
            return self.last;
        }
        let Some(ticks) = self.ticks() else { return self.last };
        if let Some((_, before)) = self.prev
            && let Some((user, system)) = busy(before, ticks)
        {
            self.last = Some(CpuTotal { user, system, cores: self.cores });
        }
        self.prev = Some((now, ticks));
        self.last
    }

    fn ticks(&self) -> Option<Ticks> {
        let mut info: libc::host_cpu_load_info = unsafe { zeroed() };
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        let r = unsafe {
            libc::host_statistics(self.host, libc::HOST_CPU_LOAD_INFO, (&raw mut info).cast(), &mut count)
        };
        (r == libc::KERN_SUCCESS).then_some(info.cpu_ticks)
    }

    pub fn memory(&self) -> Memory {
        let mut m = Memory { total: self.total, ..Memory::default() };
        let mut vm: libc::vm_statistics64 = unsafe { zeroed() };
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let r = unsafe {
            libc::host_statistics64(self.host, libc::HOST_VM_INFO64, (&raw mut vm).cast(), &mut count)
        };
        if r == libc::KERN_SUCCESS {
            let bytes = |pages: u32| u64::from(pages) * self.page;
            m.app = bytes(vm.internal_page_count.saturating_sub(vm.purgeable_count));
            m.wired = bytes(vm.wire_count);
            m.compressed = bytes(vm.compressor_page_count);
            m.used = m.app + m.wired + m.compressed;
            m.cached = bytes(vm.external_page_count) + bytes(vm.purgeable_count);
            // The kernel counts speculative file pages as free; they are already in `cached`.
            m.free = bytes(vm.free_count.saturating_sub(vm.speculative_count));
        }
        if let Some(swap) = sysctl::<libc::xsw_usage>(c"vm.swapusage") {
            m.swap_used = swap.xsu_used;
            m.swap_total = swap.xsu_total;
        }
        m.pressure = match sysctl::<i32>(c"kern.memorystatus_vm_pressure_level") {
            Some(2) => Pressure::Warning,
            Some(4) => Pressure::Critical,
            _ => Pressure::Normal,
        };
        m
    }
}

/// (user, system) percent of all cores. Ticks are u32 and wrap after some weeks.
fn busy(before: Ticks, now: Ticks) -> Option<(f64, f64)> {
    let d = |i: i32| f64::from(now[i as usize].wrapping_sub(before[i as usize]));
    let user = d(libc::CPU_STATE_USER) + d(libc::CPU_STATE_NICE);
    let system = d(libc::CPU_STATE_SYSTEM);
    let total = user + system + d(libc::CPU_STATE_IDLE);
    (total > 0.0).then(|| (100.0 * user / total, 100.0 * system / total))
}

/// T must be plain old data of exactly the size the kernel returns.
fn sysctl<T: Copy>(name: &CStr) -> Option<T> {
    let mut value: T = unsafe { zeroed() };
    let mut len = size_of::<T>();
    let r = unsafe {
        libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &mut len, std::ptr::null_mut(), 0)
    };
    (r == 0 && len == size_of::<T>()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_adds_nice_to_user() {
        assert_eq!(busy([0, 0, 0, 0], [10, 20, 60, 10]), Some((20.0, 20.0)));
        assert_eq!(busy([5, 5, 5, 5], [5, 5, 5, 5]), None);
    }

    #[test]
    fn busy_survives_wraparound() {
        assert_eq!(busy([u32::MAX - 9, 0, u32::MAX, 0], [15, 25, 49, 0]), Some((25.0, 25.0)));
    }

    #[test]
    fn real_memory_is_plausible() {
        let m = SystemSampler::new().memory();
        assert!(m.total > 0 && m.used > 0);
        assert!(m.used <= m.total + m.total / 10);
    }
}
