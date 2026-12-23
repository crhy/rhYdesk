//! H.264 decoding for the viewer, through Cisco's openh264 (BSD-2-Clause),
//! compiled from the source bundled in the `openh264-sys2` crate - no binary
//! download and nothing fetched at run time.
//!
//! The host's NVENC encoder emits Constrained Baseline with CAVLC, SPS/PPS on
//! every IDR and no B-frames, which openh264 decodes fully. Output is the same
//! packed I420 [`DecodedFrame`] the VP8/VP9 decoder produces, so the viewer's
//! colour conversion and presentation do not care which codec carried it.

use crate::encode::DecodedFrame;
use crate::{Result, SessionError};
use openh264::formats::YUVSource;

/// Decodes an H.264 Annex-B stream.
pub struct H264Decoder {
    inner: openh264::decoder::Decoder,
}

impl H264Decoder {
    pub fn new() -> Result<H264Decoder> {
        let inner = openh264::decoder::Decoder::new()
            .map_err(|error| SessionError::Backend(format!("openh264 decoder: {error}")))?;
        Ok(H264Decoder { inner })
    }

    /// Decode one access unit. A P-frame whose reference is missing (the
    /// viewer joined mid-stream or lost a frame) is an error the caller skips
    /// until the next keyframe, as with VP8/VP9. The H.264 stream has no
    /// periodic keyframe (the encoder intra-refreshes cyclically), so the
    /// daemon forces one through `request_keyframe` when a viewer attaches or
    /// the queue overflows; that forced IDR is what this decoder recovers from.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<DecodedFrame>> {
        let picture = self
            .inner
            .decode(packet)
            .map_err(|error| SessionError::Backend(format!("openh264 decode: {error}")))?;
        let Some(picture) = picture else {
            return Ok(Vec::new());
        };
        let (width, height) = picture.dimensions();
        let (y_stride, u_stride, v_stride) = picture.strides();
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let mut yuv = Vec::with_capacity(width * height + 2 * cw * ch);
        for row in picture.y().chunks(y_stride).take(height) {
            yuv.extend_from_slice(&row[..width]);
        }
        for row in picture.u().chunks(u_stride).take(ch) {
            yuv.extend_from_slice(&row[..cw]);
        }
        for row in picture.v().chunks(v_stride).take(ch) {
            yuv.extend_from_slice(&row[..cw]);
        }
        Ok(vec![DecodedFrame {
            width: width as u32,
            height: height as u32,
            i444: false,
            yuv,
        }])
    }
}
