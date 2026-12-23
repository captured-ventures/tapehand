//! Zero allocation in steady state: after \`warm_up_thread()\` and a short warm-up, VoiceClean's
//! \`process\` must not allocate (or free) on the processing thread, through mono and stereo
//! input, link transitions, every parameter, ENABLE toggles, gate on/off and odd block sizes.
//!
//! Counting is per thread (a const-initialised thread_local flag), so allocations made by libtest's
//! other threads don't count. Keep this file to ONE #[test].
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use tapehand_engine::denoise::{p, warm_up_thread, VoiceClean, DENOISE_METERS, DENOISE_PARAMS, FRAME, LIMIT_FULL};
use tapehand_engine::params::{MeterBank, ParamBank};
use tapehand_engine::tapehand_core::AudioEffect;

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

fn bump() {
    let _ = COUNTING.try_with(|on| {
        if on.get() { let _ = COUNT.try_with(|c| c.set(c.get() + 1)); }
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 { bump(); unsafe { System.alloc(l) } }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 { bump(); unsafe { System.alloc_zeroed(l) } }
    unsafe fn realloc(&self, ptr: *mut u8, l: Layout, n: usize) -> *mut u8 { bump(); unsafe { System.realloc(ptr, l, n) } }
    unsafe fn dealloc(&self, ptr: *mut u8, l: Layout) { bump(); unsafe { System.dealloc(ptr, l) } }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Counts the allocations + frees that \`f\` makes on this thread.
fn count<R>(f: impl FnOnce() -> R) -> (u64, R) {
    COUNT.with(|c| c.set(0));
    COUNTING.with(|on| on.set(true));
    let r = f();
    COUNTING.with(|on| on.set(false));
    (COUNT.with(|c| c.get()), r)
}

struct Lcg(u64);
impl Lcg {
    fn bi(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32) / ((1u64 << 23) as f32) - 1.0
    }
}

#[test]
fn denoise_zero_alloc_in_steady_state_after_warm_up() {
    // Built "on the UI thread" (here: the same thread, before counting).
    let pb = ParamBank::new(&DENOISE_PARAMS);
    let mb = MeterBank::new(&DENOISE_METERS);
    let mut fx = VoiceClean::new(pb.clone(), mb.clone());

    // Cold thread: the first frame allocates (easyfft's thread-local FFT plans), warm-up absorbs it.
    let (cold, ()) = count(warm_up_thread);
    assert!(cold > 0, "warm_up_thread should have populated the thread-local caches");
    let (again, ()) = count(warm_up_thread);
    eprintln!("warm_up_thread: {cold} allocations+frees cold, {again} warm (throwaway state only)");

    // Preallocated test signals (outside the counted region).
    let mut rng = Lcg(1);
    let len = 1600 * FRAME;
    let voice: Vec<f32> = (0..len).map(|i| {
        let t = i as f32 / 48_000.0;
        let env = (std::f32::consts::PI * (t * 3.0).fract()).sin().powi(2);
        0.3 * env * (2.0 * std::f32::consts::PI * 140.0 * t).sin() + 0.01 * rng.bi()
    }).collect();
    let other: Vec<f32> = (0..len).map(|_| 0.02 * rng.bi()).collect();
    let mut l = vec![0.0f32; 2048];
    let mut r = vec![0.0f32; 2048];

    // The very first blocks of a fresh instance on a warmed thread (the engine's case: the insert
    // is built on the UI thread, the engine thread only ran warm_up_thread()) allocate nothing.
    let (first, ()) = count(|| {
        for k in 0..20 {
            l[..FRAME].copy_from_slice(&voice[k * FRAME..(k + 1) * FRAME]);
            r[..FRAME].copy_from_slice(&other[k * FRAME..(k + 1) * FRAME]);
            fx.process(&mut l[..FRAME], &mut r[..FRAME]);
        }
    });
    assert_eq!(first, 0, "first blocks of a fresh VoiceClean allocated/freed {first} times");

    let (n, blocks) = count(|| {
        let mut pos = 0usize;
        let mut blocks = 0u32;
        for k in 0..1200usize {
            // Odd block sizes for a stretch (FIFO path), else the engine's 480.
            let n = if (600..700).contains(&k) { [100usize, 333, 7, 1024][k % 4] } else { FRAME };
            if pos + n > len { pos = 0; }
            l[..n].copy_from_slice(&voice[pos..pos + n]);
            // L==R for a while, then L!=R, then back (link transitions both ways).
            if (k / 150) % 2 == 0 { r[..n].copy_from_slice(&voice[pos..pos + n]); } else { r[..n].copy_from_slice(&other[pos..pos + n]); }
            if k % 97 == 13 { l[0] = f32::NAN; r[1] = f32::INFINITY; } // fault LED path
            match k % 50 {
                5 => pb.set(p::LIMIT, ((k / 50) % 42) as f32),
                15 => pb.set(p::GATE_THR, if (k / 50) % 2 == 0 { 0.6 } else { 0.0 }),
                25 => pb.set(p::GATE_RANGE, ((k * 7) % 40) as f32),
                35 => pb.set(p::GATE_HOLD, ((k * 13) % 1000) as f32),
                45 => pb.set(p::ENABLE, if (k / 50) % 3 == 0 { 0.0 } else { 1.0 }),
                _ => {}
            }
            if k == 1000 { pb.set(p::LIMIT, LIMIT_FULL); }
            fx.process(&mut l[..n], &mut r[..n]);
            pos += n;
            blocks += 1;
        }
        blocks
    });
    assert_eq!(blocks, 1200);
    assert_eq!(n, 0, "VoiceClean::process allocated/freed {n} times in steady state");
    assert!(l.iter().chain(&r).all(|v| v.is_finite()));
}
