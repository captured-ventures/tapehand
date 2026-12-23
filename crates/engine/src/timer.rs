//! Absolute-deadline block clock. On Windows: QPC + high-resolution waitable timer.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows_sys::Win32::System::Threading::{
        CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
        INFINITE, TIMER_ALL_ACCESS,
    };

    pub struct Clock {
        timer: HANDLE,
        freq: i64,
        base: i64,
        n: i64,
        block_frames: i64,
        sample_rate: i64,
        pub resyncs: u64,
    }

    // HANDLE is only used from the engine thread that created it.
    unsafe impl Send for Clock {}

    pub fn now_ticks() -> i64 {
        let mut t = 0i64;
        unsafe { let _ = QueryPerformanceCounter(&mut t); }
        t
    }
    pub fn freq() -> i64 {
        let mut f = 0i64;
        unsafe { let _ = QueryPerformanceFrequency(&mut f); }
        f.max(1)
    }

    impl Clock {
        pub fn new(block_frames: usize, sample_rate: u32) -> Self {
            let timer = unsafe {
                let h = CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
                if h.is_null() {
                    CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), 0, TIMER_ALL_ACCESS)
                } else {
                    h
                }
            };
            Self { timer, freq: freq(), base: now_ticks(), n: 0, block_frames: block_frames as i64, sample_rate: sample_rate as i64, resyncs: 0 }
        }
        pub fn period_ticks(&self) -> f64 { (self.block_frames * self.freq) as f64 / self.sample_rate as f64 }
        fn deadline(&self, n: i64) -> i64 {
            self.base + ((n as i128 * self.block_frames as i128 * self.freq as i128) / self.sample_rate as i128) as i64
        }
        /// Wait until the next block deadline. Never accumulates error (deadlines are absolute).
        /// If we are more than `max_late_blocks` behind, resynchronise instead of bursting.
        pub fn wait_next(&mut self, max_late_blocks: i64) {
            self.n += 1;
            let deadline = self.deadline(self.n);
            let now = now_ticks();
            let late = now - deadline;
            if late as f64 > self.period_ticks() * max_late_blocks as f64 {
                self.base = now;
                self.n = 0;
                self.resyncs += 1;
                return;
            }
            if deadline > now {
                let hundred_ns = ((deadline - now) as i128 * 10_000_000 / self.freq as i128) as i64;
                let due = -hundred_ns.max(1); // negative = relative
                unsafe {
                    if !self.timer.is_null() && SetWaitableTimer(self.timer, &due, 0, None, std::ptr::null(), 0) != 0 {
                        WaitForSingleObject(self.timer, INFINITE);
                    } else {
                        std::thread::sleep(std::time::Duration::from_nanos(hundred_ns as u64 * 100));
                    }
                }
            }
        }
    }
    impl Drop for Clock {
        fn drop(&mut self) {
            if !self.timer.is_null() { unsafe { let _ = CloseHandle(self.timer); } }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::time::{Duration, Instant};
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    pub fn now_ticks() -> i64 { START.get_or_init(Instant::now).elapsed().as_nanos() as i64 }
    // Only the Windows clock uses its own freq(); kept so both platforms export the same items.
    #[allow(dead_code)]
    pub fn freq() -> i64 { 1_000_000_000 }
    pub struct Clock { base: Instant, n: u32, period: Duration, pub resyncs: u64 }
    impl Clock {
        pub fn new(block_frames: usize, sample_rate: u32) -> Self {
            Self { base: Instant::now(), n: 0, period: Duration::from_secs_f64(block_frames as f64 / sample_rate as f64), resyncs: 0 }
        }
        pub fn period_ticks(&self) -> f64 { self.period.as_nanos() as f64 }
        pub fn wait_next(&mut self, max_late_blocks: i64) {
            self.n += 1;
            let deadline = self.base + self.period * self.n;
            let now = Instant::now();
            if now > deadline + self.period * max_late_blocks as u32 { self.base = now; self.n = 0; self.resyncs += 1; return; }
            if deadline > now { std::thread::sleep(deadline - now); }
        }
    }
}

pub use imp::*;
