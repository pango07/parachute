//! Conversion between mono f32 and the interleaved formats a Windows audio
//! endpoint mixes in, little-endian as Windows always is.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    F32,
    I16,
    I24,
    /// Also 24-bit audio in a 32-bit container, which is left-justified.
    I32,
}

impl Sample {
    pub fn from_wave(float: bool, container_bits: u16) -> Option<Self> {
        match (float, container_bits) {
            (true, 32) => Some(Self::F32),
            (false, 16) => Some(Self::I16),
            (false, 24) => Some(Self::I24),
            (false, 32) => Some(Self::I32),
            _ => None,
        }
    }

    pub fn bytes(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24 => 3,
            Self::F32 | Self::I32 => 4,
        }
    }

    fn decode(self, b: &[u8]) -> f32 {
        match self {
            Self::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Self::I16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32_768.0,
            Self::I24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            Self::I32 => (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2_147_483_648.0) as f32,
        }
    }

    fn encode(self, v: f32, b: &mut [u8]) {
        let v = v.clamp(-1.0, 1.0);
        match self {
            Self::F32 => b.copy_from_slice(&v.to_le_bytes()),
            Self::I16 => b.copy_from_slice(&((v * 32_767.0) as i16).to_le_bytes()),
            Self::I24 => b.copy_from_slice(&((v * 8_388_607.0) as i32).to_le_bytes()[..3]),
            Self::I32 => b.copy_from_slice(&((v as f64 * 2_147_483_647.0) as i32).to_le_bytes()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub sample: Sample,
    pub channels: usize,
}

impl Layout {
    pub fn frame_bytes(self) -> usize {
        self.sample.bytes() * self.channels
    }
}

/// Appends each frame of interleaved `data` to `out` as the mean of its channels.
pub fn downmix(data: &[u8], layout: Layout, out: &mut Vec<f32>) {
    let width = layout.sample.bytes();
    out.extend(data.chunks_exact(layout.frame_bytes()).map(|frame| {
        frame.chunks_exact(width).map(|s| layout.sample.decode(s)).sum::<f32>() / layout.channels as f32
    }));
}

/// Writes each of `mono` to every channel of a frame of `out`.
pub fn interleave(mono: &[f32], layout: Layout, out: &mut [u8]) {
    let width = layout.sample.bytes();
    for (frame, v) in out.chunks_exact_mut(layout.frame_bytes()).zip(mono) {
        for sample in frame.chunks_exact_mut(width) {
            layout.sample.encode(*v, sample);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEREO_F32: Layout = Layout { sample: Sample::F32, channels: 2 };

    #[test]
    fn maps_wave_formats() {
        assert_eq!(Sample::from_wave(true, 32), Some(Sample::F32));
        assert_eq!(Sample::from_wave(false, 24), Some(Sample::I24));
        assert_eq!(Sample::from_wave(true, 64), None);
        assert_eq!(Sample::from_wave(false, 8), None);
    }

    #[test]
    fn downmixes_stereo_float_to_the_mean() {
        let data: Vec<u8> = [0.5f32, -0.5, 1.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut out = Vec::new();
        downmix(&data, STEREO_F32, &mut out);
        assert_eq!(out, [0.0, 0.5]);
    }

    #[test]
    fn ignores_a_trailing_partial_frame() {
        let mut out = Vec::new();
        downmix(&[0; 12], STEREO_F32, &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn decodes_negative_24_bit() {
        let mut out = Vec::new();
        downmix(&[0x00, 0x00, 0x80], Layout { sample: Sample::I24, channels: 1 }, &mut out);
        assert_eq!(out, [-1.0]);
    }

    #[test]
    fn interleaves_into_every_channel() {
        let layout = Layout { sample: Sample::I16, channels: 2 };
        let mut out = [0u8; 8];
        interleave(&[1.0, -1.0], layout, &mut out);
        let samples: Vec<i16> = out.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        assert_eq!(samples, [32_767, 32_767, -32_767, -32_767]);
    }

    #[test]
    fn round_trips_every_format() {
        for sample in [Sample::F32, Sample::I16, Sample::I24, Sample::I32] {
            let layout = Layout { sample, channels: 3 };
            let mono = [0.25, -0.75, 0.0, 0.999];
            let mut bytes = vec![0u8; mono.len() * layout.frame_bytes()];
            interleave(&mono, layout, &mut bytes);
            let mut back = Vec::new();
            downmix(&bytes, layout, &mut back);
            for (a, b) in mono.iter().zip(&back) {
                assert!((a - b).abs() < 1e-4, "{sample:?}: {a} became {b}");
            }
        }
    }

    #[test]
    fn clamps_loud_float_when_encoding_integers() {
        let layout = Layout { sample: Sample::I24, channels: 1 };
        let mut out = [0u8; 3];
        interleave(&[2.0], layout, &mut out);
        assert_eq!(out, [0xff, 0xff, 0x7f]);
    }
}
