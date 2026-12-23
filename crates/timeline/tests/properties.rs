//! Property tests for the T2 invariants (spec §7.3): normalization, the
//! output/source mapping, output length, and where crossfades may change audio.

use tapehand_timeline::{normalize, Cut, EditList};
use proptest::prelude::*;

/// Cuts over a small range so they overlap, touch and fall past `len` often.
fn small_cut() -> impl Strategy<Value = Cut> {
    (0u64..400, 0u64..400).prop_map(|(s, e)| Cut::new(s, e))
}

fn small_cuts() -> impl Strategy<Value = Vec<Cut>> {
    prop::collection::vec(small_cut(), 0..8)
}

/// Any u64, biased towards the extremes.
fn any_pos() -> impl Strategy<Value = u64> {
    prop_oneof![
        any::<u64>(),
        (0u64..64).prop_map(|d| u64::MAX - d),
        0u64..64,
    ]
}

fn any_cuts() -> impl Strategy<Value = Vec<Cut>> {
    prop::collection::vec(
        (any_pos(), any_pos()).prop_map(|(s, e)| Cut::new(s, e)),
        0..8,
    )
}

/// Finite audio, so bitwise comparisons are meaningful.
fn audio(max_len: usize) -> impl Strategy<Value = Vec<f32>> {
    prop::collection::vec(-1.0f32..1.0, 0..max_len)
}

fn crossfade() -> impl Strategy<Value = usize> {
    prop_oneof![0usize..64, Just(480usize), Just(usize::MAX)]
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn normalize_is_idempotent_and_canonical(c in small_cuts()) {
        let n = normalize(&c);
        prop_assert_eq!(normalize(&n), n.clone());
        for cut in &n {
            prop_assert!(cut.start < cut.end, "empty cut {:?}", cut);
        }
        for w in n.windows(2) {
            // Sorted and separated by at least one kept sample.
            prop_assert!(w[0].end < w[1].start, "{:?}", w);
        }
        prop_assert_eq!(EditList::new(&n), EditList::new(&c));
        let e = EditList::new(&c);
        prop_assert_eq!(e.cuts(), &n[..]);
        // Same set of removed samples.
        for s in 0..410u64 {
            let before = c.iter().any(|k| k.start <= s && s < k.end);
            let after = n.iter().any(|k| k.contains(s));
            prop_assert_eq!(before, after, "sample {}", s);
        }
    }

    #[test]
    fn mapping_is_strictly_increasing_and_inverse(c in small_cuts(), o in 0u64..600) {
        let e = EditList::new(&c);
        let s0 = e.out_to_src(o);
        let s1 = e.out_to_src(o + 1);
        prop_assert!(s0 < s1);
        prop_assert_eq!(e.src_to_out(s0), Some(o));
        prop_assert!(!e.cuts().iter().any(|k| k.contains(s0)));
    }

    #[test]
    fn every_source_sample_is_cut_or_maps_once(c in small_cuts(), len in 0u64..500) {
        let e = EditList::new(&c);
        let out_len = e.output_len(len);
        let mut seen = vec![false; out_len as usize];
        let mut kept = 0u64;
        for s in 0..len {
            match e.src_to_out(s) {
                None => prop_assert!(e.cuts().iter().any(|k| k.contains(s))),
                Some(o) => {
                    prop_assert!(o < out_len, "src {} -> out {} >= {}", s, o, out_len);
                    prop_assert!(!seen[o as usize], "out {} hit twice", o);
                    seen[o as usize] = true;
                    prop_assert_eq!(e.out_to_src(o), s);
                    kept += 1;
                }
            }
        }
        prop_assert_eq!(kept, out_len);
        prop_assert!(seen.iter().all(|&b| b));
    }

    #[test]
    fn output_len_is_len_minus_clipped_cuts(c in small_cuts(), len in 0u64..500) {
        let e = EditList::new(&c);
        let clipped: u64 = e
            .cuts()
            .iter()
            .map(|k| k.end.min(len).saturating_sub(k.start.min(len)))
            .sum();
        prop_assert_eq!(e.removed(len), clipped);
        prop_assert_eq!(e.output_len(len), len - clipped);
        // Brute force: count kept samples.
        let kept = (0..len).filter(|&s| !e.cuts().iter().any(|k| k.contains(s))).count() as u64;
        prop_assert_eq!(e.output_len(len), kept);
    }

    #[test]
    fn apply_length_matches_for_any_crossfade(c in small_cuts(), x in audio(400), cf in crossfade()) {
        let e = EditList::new(&c);
        prop_assert_eq!(e.apply(&x, cf).len() as u64, e.output_len(x.len() as u64));
    }

    #[test]
    fn hard_cut_is_a_pure_gather(c in small_cuts(), x in audio(400)) {
        let e = EditList::new(&c);
        let y = e.apply(&x, 0);
        for (o, v) in y.iter().enumerate() {
            prop_assert_eq!(v.to_bits(), x[e.out_to_src(o as u64) as usize].to_bits());
        }
        for j in e.joins(x.len() as u64, 0) {
            prop_assert_eq!(j.half, 0);
        }
    }

    #[test]
    fn crossfades_only_touch_their_window(c in small_cuts(), x in audio(400), cf in crossfade()) {
        let e = EditList::new(&c);
        let len = x.len() as u64;
        let hard = e.apply(&x, 0);
        let soft = e.apply(&x, cf);
        let joins = e.joins(len, cf);
        // Windows are in order, disjoint and inside the output.
        let mut prev_end = 0u64;
        for j in &joins {
            let h = j.half as u64;
            prop_assert!(j.cut.start > 0 && j.cut.end < len);
            prop_assert_eq!(Some(j.out), e.src_to_out(j.cut.end));
            prop_assert!(h <= (cf / 2) as u64 && h <= j.cut.end - j.cut.start);
            prop_assert!(j.out >= h && j.out - h >= prev_end, "{:?}", joins);
            prev_end = j.out + h;
            prop_assert!(prev_end <= hard.len() as u64);
        }
        // Joins are exactly the cuts with kept audio on both sides.
        let expected = e.cuts().iter().filter(|k| k.start > 0 && k.end < len).count();
        prop_assert_eq!(joins.len(), expected);
        for (o, (h_v, s_v)) in hard.iter().zip(&soft).enumerate() {
            let o = o as u64;
            let inside = joins.iter().any(|j| o + j.half as u64 >= j.out && o < j.out + j.half as u64);
            if !inside {
                prop_assert_eq!(h_v.to_bits(), s_v.to_bits(), "out {} changed outside a fade", o);
            }
        }
    }

    #[test]
    fn hostile_input_never_panics(c in any_cuts(), o in any_pos(), s in any_pos(), len in any_pos(),
                                  x in audio(64), cf in crossfade()) {
        let e = EditList::new(&c);
        let n = e.cuts();
        for w in n.windows(2) {
            prop_assert!(w[0].end < w[1].start);
        }
        prop_assert_eq!(normalize(n), n.to_vec());
        let _ = e.out_to_src(o);
        let _ = e.src_to_out(s);
        prop_assert!(e.removed(len) <= len);
        prop_assert_eq!(e.output_len(len), len - e.removed(len));
        let _ = e.joins(len, cf);
        let y = e.apply(&x, cf);
        prop_assert_eq!(y.len() as u64, e.output_len(x.len() as u64));
        if let Some(src) = e.src_to_out(s) {
            prop_assert_eq!(e.out_to_src(src), s);
        }
    }
}
