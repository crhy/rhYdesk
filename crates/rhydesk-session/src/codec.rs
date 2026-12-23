//! Codec-neutral video encoding and decoding for sessions.
//!
//! [`StreamCodec`] names what a frame carries on the wire. The host opens a
//! [`VideoEncoder`] for the best codec the viewer can decode - H.264 on the GPU
//! through NVENC where the host has it, VP9 (libvpx, software) otherwise - and
//! the viewer opens the matching [`VideoDecoder`] from each frame's codec.

use crate::encode::{DecodedFrame, Decoder, Encoder, Packet, VideoCodec};
use crate::Result;

/// A video codec as carried on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamCodec {
    Vp8,
    Vp9,
    H264,
}

impl StreamCodec {
    /// The codecs this build can decode, best first - what a viewer
    /// advertises to the host.
    pub fn decodable() -> &'static [StreamCodec] {
        #[cfg(not(target_os = "android"))]
        {
            &[StreamCodec::H264, StreamCodec::Vp9, StreamCodec::Vp8]
        }
        #[cfg(target_os = "android")]
        {
            &[StreamCodec::Vp9, StreamCodec::Vp8]
        }
    }
}

/// An encoder for one fixed frame size, of whichever kind was opened.
pub enum VideoEncoder {
    Vpx {
        encoder: Box<Encoder>,
        codec: VideoCodec,
    },
    #[cfg(target_os = "linux")]
    Nvenc(Box<crate::nvenc::NvencEncoder>),
}

impl VideoEncoder {
    /// A libvpx software encoder.
    pub fn software(
        codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
    ) -> Result<VideoEncoder> {
        let encoder = match codec {
            VideoCodec::Vp8 => Encoder::vp8(width, height, bitrate_kbps)?,
            VideoCodec::Vp9 => Encoder::vp9(width, height, bitrate_kbps)?,
        };
        Ok(VideoEncoder::Vpx {
            encoder: Box::new(encoder),
            codec,
        })
    }

    /// A VP9 software encoder with full-resolution chroma (I444, issue #38).
    pub fn software_full(width: u32, height: u32, bitrate_kbps: u32) -> Result<VideoEncoder> {
        Ok(VideoEncoder::Vpx {
            encoder: Box::new(Encoder::vp9_full(width, height, bitrate_kbps)?),
            codec: VideoCodec::Vp9,
        })
    }

    /// An NVENC H.264 encoder; errors when the host has no usable NVIDIA GPU.
    #[cfg(target_os = "linux")]
    pub fn h264_nvenc(width: u32, height: u32, bitrate_kbps: u32) -> Result<VideoEncoder> {
        Ok(VideoEncoder::Nvenc(Box::new(
            crate::nvenc::NvencEncoder::new(width, height, bitrate_kbps)?,
        )))
    }

    /// NVENC is Linux-only in this build.
    #[cfg(not(target_os = "linux"))]
    pub fn h264_nvenc(_width: u32, _height: u32, _bitrate_kbps: u32) -> Result<VideoEncoder> {
        Err(crate::SessionError::Backend(
            "NVENC is not built for this platform".into(),
        ))
    }

    /// What the packets carry.
    pub fn codec(&self) -> StreamCodec {
        match self {
            VideoEncoder::Vpx {
                codec: VideoCodec::Vp8,
                ..
            } => StreamCodec::Vp8,
            VideoEncoder::Vpx {
                codec: VideoCodec::Vp9,
                ..
            } => StreamCodec::Vp9,
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(_) => StreamCodec::H264,
        }
    }

    /// Whether the encoder carries full-resolution chroma (issue #38): the
    /// VP9 software encoder does when opened with I444; NVENC never does.
    pub fn i444(&self) -> bool {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.i444(),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(_) => false,
        }
    }

    pub fn encode(&mut self, pts_ms: i64, bgra: &[u8]) -> Result<Vec<Packet>> {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.encode(pts_ms, bgra),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(encoder) => encoder.encode(pts_ms, bgra),
        }
    }

    /// Re-open the encoder at a new target bitrate (issue #34): the producer
    /// lowers it when the viewer's queue grows and raises it again when the
    /// link recovers. Both backends reopen their session, so the next frame
    /// starts a fresh GOP the viewer can decode from.
    pub fn set_bitrate(&mut self, bitrate_kbps: u32) -> Result<()> {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.set_bitrate(bitrate_kbps),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(encoder) => encoder.set_bitrate(bitrate_kbps),
        }
    }

    /// Encode one frame, timing the stages separately (issue #33): the
    /// software encoder splits its BGRA→I420 conversion from the codec pass;
    /// NVENC does its row copy inside the encode, so the conversion reads as
    /// zero and the whole pass as the encode.
    pub fn encode_timed(
        &mut self,
        pts_ms: i64,
        bgra: &[u8],
    ) -> Result<(Vec<Packet>, std::time::Duration, std::time::Duration)> {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.encode_timed(pts_ms, bgra),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(encoder) => {
                let started = std::time::Instant::now();
                let packets = encoder.encode(pts_ms, bgra)?;
                Ok((packets, std::time::Duration::ZERO, started.elapsed()))
            }
        }
    }

    /// Make the next frame a keyframe (libvpx's force-keyframe flag, or an
    /// NVENC forced IDR).
    pub fn request_keyframe(&mut self) {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.request_keyframe(),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(encoder) => encoder.request_keyframe(),
        }
    }

    /// Switch the encoder between lossy and still-screen refinement coding
    /// (issue #38): VP9 marks the state, NVENC has no lossless mode and the
    /// daemon raises its bitrate instead. No codec reopen, no keyframe.
    pub fn set_still(&mut self, still: bool) -> Result<()> {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.set_still(still),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(_) => Ok(()),
        }
    }

    /// Lower the quantizer limits at runtime for still-screen refinement
    /// (issue #38 rk2b): VP9 steps the limits down with ordinary P-frames.
    /// NVENC has no runtime quantizer control and ignores this.
    pub fn set_quantizer_limits(&mut self, min_qp: u32, max_qp: u32) -> Result<()> {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.set_quantizer_limits(min_qp, max_qp),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(_) => Ok(()),
        }
    }

    pub fn flush(&mut self) -> Result<Vec<Packet>> {
        match self {
            VideoEncoder::Vpx { encoder, .. } => encoder.flush(),
            #[cfg(target_os = "linux")]
            VideoEncoder::Nvenc(encoder) => encoder.flush(),
        }
    }
}

/// A decoder for one stream codec.
pub enum VideoDecoder {
    Vpx(Decoder),
    #[cfg(not(target_os = "android"))]
    H264(crate::h264::H264Decoder),
}

impl VideoDecoder {
    /// Open a decoder for `codec`; errors for a codec this build cannot decode.
    pub fn new(codec: StreamCodec) -> Result<VideoDecoder> {
        match codec {
            StreamCodec::Vp8 => Ok(VideoDecoder::Vpx(Decoder::vp8()?)),
            StreamCodec::Vp9 => Ok(VideoDecoder::Vpx(Decoder::vp9()?)),
            #[cfg(not(target_os = "android"))]
            StreamCodec::H264 => Ok(VideoDecoder::H264(crate::h264::H264Decoder::new()?)),
            #[cfg(target_os = "android")]
            StreamCodec::H264 => Err(crate::SessionError::Backend(
                "H.264 decoding is not built for Android yet".into(),
            )),
        }
    }

    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<DecodedFrame>> {
        match self {
            VideoDecoder::Vpx(decoder) => decoder.decode(packet),
            #[cfg(not(target_os = "android"))]
            VideoDecoder::H264(decoder) => decoder.decode(packet),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A frame of flat colour plus a moving bright block.
    fn scene(width: u32, height: u32, phase: u32) -> Vec<u8> {
        let mut out = vec![0u8; (width * height * 4) as usize];
        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = i as u32 % width;
            let y = i as u32 / width;
            let inside = (x / 32 + phase).is_multiple_of(6) && (y / 32).is_multiple_of(3);
            let v = if inside { 230 } else { 40 + (x % 64) as u8 };
            px.copy_from_slice(&[v, v / 2, 255 - v, 0xFF]);
        }
        out
    }

    #[test]
    fn nvenc_h264_round_trips_through_openh264_above_30db() {
        let (w, h) = (640u32, 480u32);
        let mut encoder = match VideoEncoder::h264_nvenc(w, h, 4000) {
            Ok(encoder) => encoder,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        assert_eq!(encoder.codec(), StreamCodec::H264);
        let mut decoder = VideoDecoder::new(StreamCodec::H264).unwrap();
        let mut worst = f64::INFINITY;
        for i in 0..8u32 {
            let frame = scene(w, h, i);
            let packets = encoder.encode(i64::from(i) * 33, &frame).unwrap();
            assert_eq!(packets.len(), 1, "one packet per frame, no lag");
            let decoded = decoder.decode(&packets[0].data).unwrap();
            assert_eq!(decoded.len(), 1, "frame {i} decodes immediately");
            assert_eq!((decoded[0].width, decoded[0].height), (w, h));
            let psnr = crate::psnr_bgra(&frame, &decoded[0].to_bgra());
            worst = worst.min(psnr);
        }
        eprintln!("NVENC H.264 -> openh264 round trip: worst {worst:.1} dB");
        assert!(worst > 30.0, "worst frame {worst:.1} dB");
    }

    /// A static screen lets CBR fall to a very low QP; the next full-contrast
    /// change must still be a Baseline stream that openh264 accepts.
    #[test]
    fn nvenc_output_decodes_after_a_static_screen_flips_to_full_contrast() {
        let (w, h) = (1920u32, 1080u32);
        let mut encoder = match VideoEncoder::h264_nvenc(w, h, 4000) {
            Ok(encoder) => encoder,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let mut decoder = VideoDecoder::new(StreamCodec::H264).unwrap();
        let size = (w * h * 4) as usize;
        for i in 0..60u8 {
            let level = if (i / 15) % 2 == 0 { 0 } else { 255 };
            let packets = encoder
                .encode(i64::from(i) * 33, &vec![level; size])
                .unwrap();
            for packet in packets {
                let decoded = decoder.decode(&packet.data);
                assert!(decoded.is_ok(), "frame {i}: {:?}", decoded.err());
            }
        }
    }

    #[test]
    fn a_viewer_advertises_h264_first_on_desktop_builds() {
        assert_eq!(StreamCodec::decodable()[0], StreamCodec::H264);
        assert!(StreamCodec::decodable().contains(&StreamCodec::Vp9));
    }
}
