//! Tiny built-in effects (useful for tests and as placeholders).
use tapehand_core::{db_to_gain, AudioEffect};

/// Static gain insert.
pub struct GainEffect {
    pub gain: f32,
}
impl GainEffect {
    pub fn new(gain: f32) -> Self { Self { gain } }
    pub fn from_db(db: f32) -> Self { Self { gain: db_to_gain(db) } }
}
impl AudioEffect for GainEffect {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        for v in left.iter_mut() { *v *= self.gain; }
        for v in right.iter_mut() { *v *= self.gain; }
    }
}
