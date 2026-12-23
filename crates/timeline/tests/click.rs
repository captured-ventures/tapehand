//! Known-answer click test: a 1 s cut out of a sine that is not phase-continuous
//! across the cut clicks with a hard join and does not with the default fade.
//!
//! Click metric: `max |out[i+1] − out[i]|` over the whole output.
//!
//! Threshold derivation. Let `x[n] = A·sin(ω n)` with `ω = 2π f / 48000`. Away
//! from a fade, consecutive samples differ by `|A·(sin(ω(n+1)) − sin(ω n))| =
//! 2A·|sin(ω/2)·cos(ω(n + ½))| ≤ A·ω`. Inside a fade of half-width `h` the output
//! is `y_k = c_k·u_k + s_k·v_k`, where `u_k = x[a+k]` and `v_k = x[b+k]` are two
//! contiguous stretches of the same sine (each with slope ≤ `A·ω`), `c_k =
//! cos θ_k`, `s_k = sin θ_k`, and `θ` steps by `Δθ = π/(4h)`. The product rule
//! gives
//!
//! `Δy = c_{k+1}·Δu + s_{k+1}·Δv + u_k·Δc + v_k·Δs`.
//!
//! - Signal terms: `(c + s)·A·ω ≤ √2·A·ω` (the equal-power bump, θ ∈ [0, π/2]).
//! - Fade terms: `|Δc| + |Δs| = 2 sin(Δθ/2)·(|sin θ̄| + |cos θ̄|) ≤ √2·Δθ`
//!   (θ̄ the midpoint), times `|u|, |v| ≤ A`, so `≤ √2·A·Δθ`.
//!
//! So `max |Δy| ≤ √2·A·(ω + π/(4h))`. The two steps from the hard-cut audio
//! into and out of the fade are smaller: `≤ A·ω + A·(1 − cos(Δθ/2) +
//! sin(Δθ/2)) ≈ A·(ω + Δθ/2)`. Add a margin of `8·2⁻²³·A` for rounding the
//! input and the output to f32 (f32's relative precision is 2⁻²³, and the
//! difference of two outputs, each a weighted sum of two rounded inputs, carries
//! a few such errors): a rounding allowance, not a fudge factor.
//!
//! A hard join instead jumps by `|x[b] − x[a−1]|`, which for a non-integer
//! number of cycles in the cut is generally of order A.

use tapehand_timeline::{ms_to_samples, Cut, EditList, DEFAULT_CROSSFADE_MS, SAMPLE_RATE};
use std::f64::consts::{PI, SQRT_2};

fn max_jump(y: &[f32]) -> (f64, usize) {
    y.windows(2)
        .enumerate()
        .map(|(i, w)| ((f64::from(w[1]) - f64::from(w[0])).abs(), i))
        .fold((0.0, 0), |m, v| if v.0 > m.0 { v } else { m })
}

#[test]
fn crossfade_removes_the_click() {
    let sr = f64::from(SAMPLE_RATE);
    let f = 997.3; // 997.3 cycles in the 1 s cut: a 0.3-cycle phase jump at a hard join
    let amp = 0.5;
    let n = 3 * SAMPLE_RATE as usize;
    let omega = 2.0 * PI * f / sr;
    let x: Vec<f32> = (0..n)
        .map(|i| (amp * (omega * i as f64).sin()) as f32)
        .collect();

    let s = u64::from(SAMPLE_RATE);
    let e = EditList::new(&[Cut::new(s, 2 * s)]);
    let j = s as usize; // output sample where the post-cut audio starts

    let cf = ms_to_samples(DEFAULT_CROSSFADE_MS);
    let h = e.joins(n as u64, cf)[0].half;
    assert_eq!(h, 240);

    let signal_slope = amp * omega;
    let threshold = SQRT_2 * amp * (omega + PI / (4.0 * h as f64)) + 8.0 * amp * 2f64.powi(-23);

    let hard = e.apply(&x, 0);
    let (hard_max, hard_at) = max_jump(&hard);
    let hard_join = (f64::from(hard[j]) - f64::from(hard[j - 1])).abs();

    let soft = e.apply(&x, cf);
    let (soft_max, soft_at) = max_jump(&soft);

    println!("A = {amp}, f = {f} Hz, omega = {omega:.6} rad/sample, h = {h}");
    println!(
        "signal max slope A*omega       = {signal_slope:.6} ({:.4} A)",
        signal_slope / amp
    );
    println!(
        "threshold sqrt2*A*(w + pi/4h)  = {threshold:.6} ({:.4} A, {:.4} x A*omega)",
        threshold / amp,
        threshold / signal_slope
    );
    println!(
        "hard join jump |y[j]-y[j-1]|   = {hard_join:.6} ({:.4} A)",
        hard_join / amp
    );
    println!("hard max jump                  = {hard_max:.6} at {hard_at}");
    println!(
        "crossfaded max jump            = {soft_max:.6} ({:.4} A) at {soft_at}",
        soft_max / amp
    );

    assert!(
        hard_join > threshold,
        "hard join should click: {hard_join} <= {threshold}"
    );
    assert_eq!(hard_at, j - 1, "the largest hard-cut jump is at the join");
    assert!(
        soft_max < threshold,
        "crossfade should not click: {soft_max} >= {threshold}"
    );
    // And it is far below the click.
    assert!(soft_max < 0.25 * hard_join);
}
