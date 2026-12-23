//! Console fader law: position 0..1 <-> dB. -inf at 0, +12 dB at 1, 0 dB at 0.78.
//! Shared by the GUI fader widget and every control surface (a fader target's [crate::Value::Norm]
//! is this position).

/// Gain shown / stored for a fader at the bottom (effectively -inf).
pub const MIN_DB: f32 = -120.0;
const FADER_PTS: [(f32, f32); 10] = [
    (0.0, -90.0), (0.06, -60.0), (0.17, -40.0), (0.27, -30.0), (0.40, -20.0), (0.56, -10.0), (0.67, -5.0), (0.78, 0.0), (0.89, 6.0), (1.0, 12.0),
];
/// Scale marks drawn next to a fader (dB).
pub const FADER_MARKS: [f32; 9] = [12.0, 6.0, 0.0, -5.0, -10.0, -20.0, -30.0, -40.0, -60.0];
/// Fader position of 0 dB (unity).
pub const UNITY_POS: f32 = 0.78;

pub fn fader_pos_to_db(t: f32) -> f32 {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    if t <= 0.0005 { return MIN_DB; }
    for w in FADER_PTS.windows(2) {
        let ((t0, d0), (t1, d1)) = (w[0], w[1]);
        if t <= t1 { return d0 + (d1 - d0) * (t - t0) / (t1 - t0); }
    }
    12.0
}

pub fn fader_db_to_pos(db: f32) -> f32 {
    if db.is_nan() || db <= -90.0 { return 0.0; }
    for w in FADER_PTS.windows(2) {
        let ((t0, d0), (t1, d1)) = (w[0], w[1]);
        if db <= d1 { return t0 + (t1 - t0) * (db - d0) / (d1 - d0); }
    }
    1.0
}

/// "-inf" at or below -90 dB, else signed with one decimal ("+0.0", "-6.5").
pub fn fmt_db(db: f32) -> String {
    if db <= -90.0 { "-inf".into() } else { format!("{:+.1}", db) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn law_anchors_and_round_trip() {
        assert_eq!(fader_pos_to_db(UNITY_POS), 0.0);
        assert_eq!(fader_db_to_pos(0.0), UNITY_POS);
        assert_eq!(fader_pos_to_db(0.0), MIN_DB);
        assert_eq!(fader_pos_to_db(1.0), 12.0);
        assert_eq!(fader_db_to_pos(MIN_DB), 0.0);
        assert_eq!(fader_db_to_pos(40.0), 1.0);
        for db in [-60.0f32, -33.3, -20.0, -6.5, -0.5, 3.0, 11.9] {
            assert!((fader_pos_to_db(fader_db_to_pos(db)) - db).abs() < 1e-3, "{db}");
        }
        assert_eq!(fader_pos_to_db(f32::NAN), MIN_DB);
        assert_eq!(fader_db_to_pos(f32::NAN), 0.0);
        assert_eq!(fmt_db(-100.0), "-inf");
        assert_eq!(fmt_db(0.0), "+0.0");
    }
}
