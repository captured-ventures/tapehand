//! The STREAM loudness wiring through the real engine thread (Engine::start): the handle's
//! loudness accessors, bus_latency following the limiter, the meter's running / stand-by control,
//! and the thread surviving its Voice Clean warm-up. Polls with a timeout (the engine ticks
//! every 10 ms in real time).
use std::time::{Duration, Instant};

use tapehand_engine::loudness::{m, p, LIM_LATENCY, LOUDNESS_METERS, LOUDNESS_PARAMS};
use tapehand_engine::{BusId, Engine};

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn engine_loudness_accessors_and_bus_latency() {
    let h = Engine::start();
    assert_eq!(h.loudness_params().specs().len(), LOUDNESS_PARAMS.len());
    assert_eq!(h.loudness_meters().names(), &LOUDNESS_METERS[..]);
    // defaults: limiter and ride off
    assert_eq!(h.loudness_params().get(p::LIM_ON), 0.0);
    assert_eq!(h.loudness_params().get(p::RIDE_ON), 0.0);
    wait_for("engine ticks", || h.stats().ticks > 3);
    assert!(h.is_running(), "engine thread alive after warm-up");
    assert_eq!(h.bus_latency(BusId::STREAM), Some(0));
    assert_eq!(h.bus_latency(BusId::MONITOR), Some(0));
    assert_eq!(h.bus_latency(BusId(tapehand_engine::MAX_BUSES as u8)), None);

    h.loudness_params().set(p::LIM_ON, 1.0);
    wait_for("STREAM latency 96", || h.bus_latency(BusId::STREAM) == Some(LIM_LATENCY as u32));
    h.loudness_params().set(p::LIM_ON, 0.0);
    wait_for("STREAM latency 0", || h.bus_latency(BusId::STREAM) == Some(0));

    // meter control reaches the engine thread's meter
    wait_for("led:running on", || h.loudness_meters().load(m::LED_RUNNING) == 1.0);
    h.loudness_control().set_running(false);
    wait_for("led:running off", || h.loudness_meters().load(m::LED_RUNNING) == 0.0);
    h.loudness_control().set_running(true);
    wait_for("led:running on again", || h.loudness_meters().load(m::LED_RUNNING) == 1.0);
    assert!(h.is_running());
    h.shutdown();
}
