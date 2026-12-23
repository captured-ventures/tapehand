use std::sync::atomic::{AtomicU32, Ordering};

/// Lock-free f32 cell (bit-cast into an AtomicU32).
#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub const fn zero() -> Self { Self(AtomicU32::new(0)) }
    #[inline]
    pub fn load(&self) -> f32 { f32::from_bits(self.0.load(Ordering::Relaxed)) }
    #[inline]
    pub fn store(&self, v: f32) { self.0.store(v.to_bits(), Ordering::Relaxed) }
    /// Max-accumulate. Only valid for non-negative finite values (their bit patterns order like u32).
    #[inline]
    pub fn fetch_max_pos(&self, v: f32) {
        let v = if v.is_finite() && v > 0.0 { v } else { return };
        self.0.fetch_max(v.to_bits(), Ordering::Relaxed);
    }
    /// Read and reset to 0.
    #[inline]
    pub fn take(&self) -> f32 { f32::from_bits(self.0.swap(0, Ordering::Relaxed)) }
}
