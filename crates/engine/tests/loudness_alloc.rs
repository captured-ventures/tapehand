//! Zero allocation in every process path (meter, limiter, ride, master incl. engage switching,
//! 1 Hz rescans, reset / stand-by), counted by a global allocator armed per thread.
mod loudness_common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use loudness_common::*;
use tapehand_engine::loudness::{p, AutoRide, LoudnessMaster, LoudnessMeter, TruePeakLimiter, LOUDNESS_METERS, LOUDNESS_PARAMS};
use tapehand_engine::params::{MeterBank, ParamBank};

struct Counting;
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
thread_local! { static ARMED: Cell<bool> = const { Cell::new(false) }; }

fn armed() -> bool { ARMED.try_with(|a| a.get()).unwrap_or(false) }

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if armed() { ALLOCS.fetch_add(1, Ordering::Relaxed); }
        System.alloc(l)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, l: Layout) {
        if armed() { ALLOCS.fetch_add(1, Ordering::Relaxed); }
        System.dealloc(ptr, l)
    }
    unsafe fn realloc(&self, ptr: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if armed() { ALLOCS.fetch_add(1, Ordering::Relaxed); }
        System.realloc(ptr, l, n)
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn loudness_alloc_zero_in_process() {
    let params = ParamBank::new(&LOUDNESS_PARAMS);
    let bank = MeterBank::new(&LOUDNESS_METERS);
    let mut meter = LoudnessMeter::new(Some(bank.clone()));
    let control = meter.control().clone();
    let mut lm = LoudnessMaster::new(params.clone(), Some(bank.clone()));
    let mut lim = TruePeakLimiter::new();
    let mut ride = AutoRide::new();
    let src = noise_block(48_000 * 4);
    let mut l = vec![0.0f32; 480];
    let mut r = vec![0.0f32; 480];

    // positive control: the counter does see an allocation on this thread when armed
    ARMED.with(|a| a.set(true));
    let probe = std::hint::black_box(Box::new(1u64));
    drop(probe);
    ARMED.with(|a| a.set(false));
    assert!(ALLOCS.swap(0, Ordering::Relaxed) >= 2, "counting allocator is not counting");

    ARMED.with(|a| a.set(true));
    for blk in 0..7000usize {
        // 70 s: crosses the 60 s LRA settling point and 70 rescans
        let off = (blk * 480) % (src.len() - 480);
        l.copy_from_slice(&src[off..off + 480]);
        r.copy_from_slice(&src[off..off + 480]);
        match blk {
            500 => params.set(p::LIM_ON, 1.0),
            900 => params.set(p::RIDE_ON, 1.0),
            2000 => params.set(p::LIM_AUTO_REL, 0.0),
            3000 => control.set_running(false),
            3300 => control.set_running(true),
            4000 => control.request_reset(),
            5000 => params.set(p::LIM_ON, 0.0),
            5500 => params.set(p::RIDE_ON, 0.0),
            6000 => meter.refresh(),
            _ => {}
        }
        lm.process(&mut l, &mut r);
        meter.process(&l, &r);
        lim.process(&mut l, &mut r);
        ride.process(&mut l, &mut r);
    }
    ARMED.with(|a| a.set(false));
    assert_eq!(ALLOCS.load(Ordering::Relaxed), 0, "allocations on the process path");
    assert!(meter.integrated() > -100.0);
}

fn noise_block(n: usize) -> Vec<f32> {
    let mut rng = Lcg(77);
    (0..n).map(|i| ((if (i / 24_000) % 3 == 0 { 1.5 } else { 0.2 }) * rng.next_f64()) as f32).collect()
}
