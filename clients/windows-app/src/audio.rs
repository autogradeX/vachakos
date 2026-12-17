//! Push-to-talk audio, the OS-neutral part: the format the brain takes and
//! the level shown while the user talks.

/// What the brain takes: PCM16, mono, little endian.
pub const SAMPLE_RATE: u32 = 24_000;
pub const CHANNELS: u16 = 1;
pub const BITS: u16 = 16;
/// One microphone buffer: 40 ms.
pub const CHUNK_BYTES: usize = (SAMPLE_RATE as usize * 2 * 40) / 1000;

/// Loudness of one chunk, 0.0 (silence) to 1.0 (full scale): the peak, which
/// is what a level dot should follow.
pub fn level(pcm: &[u8]) -> f32 {
    let peak = pcm
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    (peak as f32 / i16::MAX as f32).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_follows_the_peak_and_ignores_a_stray_byte() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0, 0, 0, 0]), 0.0);
        let half = (i16::MAX / 2).to_le_bytes();
        assert!((level(&[0, 0, half[0], half[1], 7]) - 0.5).abs() < 0.01);
        assert_eq!(level(&i16::MIN.to_le_bytes()), 1.0);
        assert_eq!(CHUNK_BYTES, 1920);
    }
}
