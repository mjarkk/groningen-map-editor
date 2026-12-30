//! Pictures as H.264 video, for the web view: a picture that differs little from the one before is a few kilobytes, and
//! made in a few milliseconds.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use openh264::encoder::{
    BitRate, ColorPrimaries, Complexity, Encoder, EncoderConfig, FrameRate, FrameType,
    RateControlMode, TransferCharacteristics, VuiConfig,
};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use openh264::{OpenH264API, Timestamp};

use crate::render::Picture;

/// What a stream is made for. For another one, start again.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Form {
    /// Both even.
    pub width: u32,
    pub height: u32,
    pub bits_per_s: u32,
    pub per_s: u32,
}

pub struct Video {
    pub form: Form,
    /// Its pictures are timed from here.
    pub began: Instant,
    encoder: Encoder,
    yuv: YUVBuffer,
    pictures: u64,
}

impl Video {
    pub fn new(form: Form) -> Result<Self> {
        // The encoder converts with the numbers of BT.601; the colours themselves are those of a screen.
        let colors = VuiConfig::bt601()
            .color_primaries(ColorPrimaries::Bt709)
            .transfer_characteristics(TransferCharacteristics::Srgb);
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(form.bits_per_s))
            .max_frame_rate(FrameRate::from_hz(form.per_s as f32))
            // By the clock: pictures come slower than asked for, and what one may take should not depend on that.
            .rate_control_mode(RateControlMode::Timestamp)
            // Rather a coarser picture than none while everything moves.
            .skip_frames(false)
            .scene_change_detect(false)
            .background_detection(false)
            .complexity(Complexity::Low)
            .num_threads(1)
            .vui(colors);
        let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| anyhow!("cannot make video: {e}"))?;
        let mut quiet = openh264_sys2::WELS_LOG_QUIET;
        // SAFETY: this option takes a number, and may be set before the encoder is started. It says on the terminal
        // otherwise that pictures are not skipped.
        unsafe {
            let level = (&raw mut quiet).cast();
            encoder
                .raw_api()
                .set_option(openh264_sys2::ENCODER_OPTION_TRACE_LEVEL, level);
        }
        Ok(Self {
            form,
            began: Instant::now(),
            encoder,
            yuv: YUVBuffer::new(form.width as usize, form.height as usize),
            pictures: 0,
        })
    }

    /// The next picture, taken `at` this long after the start, and whether it can be shown without those before it.
    /// `whole` asks for one that can.
    pub fn add(&mut self, picture: &Picture, whole: bool, at: Duration) -> Result<(Vec<u8>, bool)> {
        let size = (self.form.width as usize, self.form.height as usize);
        if (picture.width as usize, picture.height as usize) != size {
            return Err(anyhow!("a picture of another size in the same video"));
        }
        if whole && self.pictures > 0 {
            self.encoder.force_intra_frame();
        }
        self.yuv.read_bgra8(BgraSliceU8::new(&picture.pixels, size));
        let at = Timestamp::from_millis(at.as_millis() as u64);
        self.pictures += 1;
        let out = self
            .encoder
            .encode_at(&self.yuv, at)
            .map_err(|e| anyhow!("cannot make video: {e}"))?;
        Ok((out.to_vec(), out.frame_type() == FrameType::IDR))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_starts_whole_and_stays_within_its_rate() {
        let form = Form {
            width: 320,
            height: 180,
            bits_per_s: 800_000,
            per_s: 60,
        };
        let mut video = Video::new(form).unwrap();
        let mut sent = 0;
        for i in 0..120u32 {
            let pixels = (0..320 * 180u32).flat_map(|p| {
                let (x, y) = (p % 320 + i * 3, p / 320);
                [
                    (x * 3) as u8,
                    (y * 5) as u8,
                    ((x / 9 + y / 7) * 60) as u8,
                    0,
                ]
            });
            let picture = Picture {
                width: 320,
                height: 180,
                pixels: pixels.collect(),
                stats: Default::default(),
            };
            let at = Duration::from_millis(u64::from(i) * 1000 / 60);
            let (data, whole) = video.add(&picture, i == 60, at).unwrap();
            assert_eq!(whole, i % 60 == 0, "{i}");
            assert!(data.starts_with(&[0, 0, 0, 1]), "{i}");
            sent += data.len();
        }
        // Two seconds.
        assert!(sent < 260_000, "{sent}");
    }
}
