//! Issue #38's measurement: a fixed desktop image with small coloured text
//! through the real encode and decode path, recording PSNR for brightness and
//! colour, SSIM for brightness, bitrate and time per frame - for libvpx
//! (I420 and I444) and NVENC H.264. The numbers land in the task notes.

use rhydesk_session::{
    bgra_to_i420_packed, bgra_to_i444_packed, psnr_bgra, Decoder, StreamCodec, VideoCodec,
    VideoDecoder, VideoEncoder,
};

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
const FRAMES: usize = 12;

/// The fixed desktop: a dark background, coloured bars and small coloured
/// text - the content a blurry remote session ruins.
fn desktop_image() -> Vec<u8> {
    let mut img = vec![0x22u8; WIDTH * HEIGHT * 4];
    let bars: [(u8, u8, u8); 6] = [
        (255, 60, 60),
        (60, 255, 60),
        (60, 120, 255),
        (255, 220, 60),
        (220, 60, 255),
        (60, 220, 220),
    ];
    for (i, bar) in bars.iter().enumerate() {
        let x0 = 40 + i * 200;
        for y in (HEIGHT - 60)..HEIGHT {
            for x in x0..x0 + 160 {
                let p = (y * WIDTH + x) * 4;
                img[p] = bar.0;
                img[p + 1] = bar.1;
                img[p + 2] = bar.2;
                img[p + 3] = 0xFF;
            }
        }
    }
    draw_text(&mut img, 60, 80, "Text", (255, 80, 80));
    draw_text(&mut img, 60, 120, "ok 123", (80, 255, 120));
    draw_text(&mut img, 600, 300, "text", (255, 255, 80));
    img
}

/// A 5x7 font for the glyphs the text needs (bit 4 is the left column).
const FONT: [(char, [u8; 7]); 10] = [
    ('T', [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04]),
    ('e', [0x00, 0x00, 0x1E, 0x21, 0x3F, 0x20, 0x1E]),
    ('x', [0x00, 0x00, 0x22, 0x14, 0x08, 0x14, 0x22]),
    ('t', [0x04, 0x04, 0x3E, 0x04, 0x04, 0x24, 0x18]),
    ('o', [0x00, 0x00, 0x1E, 0x21, 0x21, 0x21, 0x1E]),
    ('k', [0x21, 0x12, 0x0C, 0x0C, 0x12, 0x21, 0x00]),
    ('1', [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E]),
    ('2', [0x1E, 0x21, 0x01, 0x06, 0x08, 0x10, 0x3F]),
    ('3', [0x3E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x3E]),
    (' ', [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
];

fn draw_text(img: &mut [u8], x0: usize, y0: usize, text: &str, color: (u8, u8, u8)) {
    for (ci, ch) in text.chars().enumerate() {
        let (_, rows) = FONT
            .iter()
            .find(|(g, _)| *g == ch)
            .expect("glyph in the font");
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..5 {
                if bits & (1 << (4 - col)) != 0 {
                    let x = x0 + ci * 6 + col;
                    let y = y0 + row;
                    if x < WIDTH && y < HEIGHT {
                        let p = (y * WIDTH + x) * 4;
                        img[p] = color.0;
                        img[p + 1] = color.1;
                        img[p + 2] = color.2;
                        img[p + 3] = 0xFF;
                    }
                }
            }
        }
    }
}

/// PSNR of one plane against its reference, over 0..255 samples.
fn psnr_plane(reference: &[u8], decoded: &[u8]) -> f64 {
    let n = reference.len().min(decoded.len());
    let mut sum = 0f64;
    for i in 0..n {
        let d = reference[i] as f64 - decoded[i] as f64;
        sum += d * d;
    }
    if sum == 0.0 {
        return f64::INFINITY;
    }
    10.0 * (255.0f64 * 255.0 / (sum / n as f64)).log10()
}

/// SSIM of the Y plane over 8x8 windows (standard constants): the brightness
/// structure measure the issue asks for.
fn ssim_luma(reference: &[u8], decoded: &[u8]) -> f64 {
    let c1 = (0.01f64 * 255.0).powi(2);
    let c2 = (0.03f64 * 255.0).powi(2);
    let mut total = 0f64;
    let mut count = 0;
    for by in (0..HEIGHT).step_by(8) {
        for bx in (0..WIDTH).step_by(8) {
            let (mut wy, mut wx, mut wxy, mut wy2, mut wx2) = (0.0, 0.0, 0.0, 0.0, 0.0);
            let mut n = 0usize;
            for y in by..(by + 8).min(HEIGHT) {
                for x in bx..(bx + 8).min(WIDTH) {
                    let r = reference[y * WIDTH + x] as f64;
                    let d = decoded[y * WIDTH + x] as f64;
                    wy += r;
                    wx += d;
                    wxy += r * d;
                    wy2 += r * r;
                    wx2 += d * d;
                    n += 1;
                }
            }
            let nf = n as f64;
            let mu_r = wy / nf;
            let mu_d = wx / nf;
            let num = (2.0 * mu_r * mu_d + c1) * (2.0 * wxy / nf - 2.0 * mu_r * mu_d + c2);
            let den =
                (mu_r * mu_r + mu_d * mu_d + c1) * (wy2 / nf + wx2 / nf - 2.0 * mu_r * mu_d + c2);
            total += num / den;
            count += 1;
        }
    }
    total / count as f64
}

struct Measurement {
    psnr_y: f64,
    psnr_c: f64,
    ssim: f64,
    kbps: f64,
    ms_per_frame: f64,
    psnr_bgra: f64,
}

fn measure(encoder: &mut VideoEncoder, decoder: &mut VideoDecoder, image: &[u8]) -> Measurement {
    let mut bytes = 0usize;
    let mut encode_ns = 0u128;
    let mut last = None;
    for i in 0..FRAMES {
        let started = std::time::Instant::now();
        let packets = encoder.encode(i as i64 * 33, image).expect("encode");
        encode_ns += started.elapsed().as_nanos();
        for packet in &packets {
            bytes += packet.data.len();
            if let Some(frame) = decoder.decode(&packet.data).expect("decode").pop() {
                last = Some(frame);
            }
        }
    }
    let decoded = last.expect("a decoded frame");
    let reference = if encoder.i444() {
        bgra_to_i444_packed(image, WIDTH, HEIGHT)
    } else {
        bgra_to_i420_packed(image, WIDTH, HEIGHT)
    };
    let bgra = decoded.to_bgra();
    let plane = WIDTH * HEIGHT;
    Measurement {
        psnr_y: psnr_plane(&reference[..plane], &decoded.yuv[..plane]),
        psnr_c: psnr_plane(&reference[plane..], &decoded.yuv[plane..]),
        ssim: ssim_luma(&reference[..plane], &decoded.yuv[..plane]),
        kbps: bytes as f64 * 8.0 / (FRAMES as f64 * 0.033) / 1000.0,
        ms_per_frame: encode_ns as f64 / FRAMES as f64 / 1_000_000.0,
        psnr_bgra: psnr_bgra(image, &bgra),
    }
}

#[test]
fn the_fixed_desktop_measurements_for_libvpx_and_nvenc() {
    let image = desktop_image();

    // Today's path: VP9 I420 at the configured bitrate.
    let mut vp9 =
        VideoEncoder::software(VideoCodec::Vp9, WIDTH as u32, HEIGHT as u32, 2000).expect("vp9");
    let mut vp9_dec = VideoDecoder::new(StreamCodec::Vp9).expect("decoder");
    let today = measure(&mut vp9, &mut vp9_dec, &image);
    eprintln!(
        "VP9 I420 2000kbps: PSNR-Y {:.1} dB, PSNR-C {:.1} dB, SSIM {:.3}, {:.0} kbps, {:.1} ms/frame, BGRA {:.1} dB",
        today.psnr_y, today.psnr_c, today.ssim, today.kbps, today.ms_per_frame, today.psnr_bgra
    );
    assert!(
        today.psnr_y > 38.0,
        "VP9 I420 brightness {:.1} dB is too low",
        today.psnr_y
    );
    assert!(
        today.ssim > 0.95,
        "VP9 I420 SSIM {:.3} is too low",
        today.ssim
    );

    // Issue #38: full-resolution chroma keeps colour sharp.
    let mut full =
        VideoEncoder::software_full(WIDTH as u32, HEIGHT as u32, 2000).expect("vp9 i444");
    let mut full_dec = VideoDecoder::new(StreamCodec::Vp9).expect("decoder");
    let sharp = measure(&mut full, &mut full_dec, &image);
    eprintln!(
        "VP9 I444 2000kbps: PSNR-Y {:.1} dB, PSNR-C {:.1} dB, SSIM {:.3}, {:.0} kbps, {:.1} ms/frame, BGRA {:.1} dB",
        sharp.psnr_y, sharp.psnr_c, sharp.ssim, sharp.kbps, sharp.ms_per_frame, sharp.psnr_bgra
    );
    assert!(
        sharp.psnr_bgra > today.psnr_bgra + 2.0,
        "I444 colour {:.1} dB did not beat I420 {:.1} dB by 2 dB",
        sharp.psnr_bgra,
        today.psnr_bgra
    );

    // NVENC H.264 where the GPU can open it; the machine's memory may be full.
    match VideoEncoder::h264_nvenc(WIDTH as u32, HEIGHT as u32, 4000) {
        Ok(mut nvenc) => {
            let mut nvenc_dec = VideoDecoder::new(StreamCodec::H264).expect("h264 decoder");
            let hw = measure(&mut nvenc, &mut nvenc_dec, &image);
            eprintln!(
                "NVENC H264 4000kbps: PSNR-Y {:.1} dB, PSNR-C {:.1} dB, SSIM {:.3}, {:.0} kbps, {:.1} ms/frame, BGRA {:.1} dB",
                hw.psnr_y, hw.psnr_c, hw.ssim, hw.kbps, hw.ms_per_frame, hw.psnr_bgra
            );
            assert!(
                hw.psnr_y > 35.0,
                "NVENC brightness {:.1} dB is too low",
                hw.psnr_y
            );
        }
        Err(error) => eprintln!("NVENC not measured: {error}"),
    }
}

/// The still-screen refinement's codec mode on the same image: a still
/// desktop encoded losslessly must come back byte-exact (the I420 the encoder
/// converted it to, which is what the viewer shows).
#[test]
fn a_still_desktop_refined_losslessly_is_pixel_exact() {
    let image = desktop_image();
    let mut encoder =
        VideoEncoder::software(VideoCodec::Vp9, WIDTH as u32, HEIGHT as u32, 2000).expect("vp9");
    encoder.set_still(true).expect("lossless");
    let mut decoder = Decoder::vp9().expect("decoder");
    let packets = encoder.encode(0, &image).expect("encode");
    assert!(!packets.is_empty());
    let frames = decoder.decode(&packets[0].data).expect("decode");
    assert_eq!(frames.len(), 1);
    let reference = bgra_to_i420_packed(&image, WIDTH, HEIGHT);
    assert_eq!(
        frames[0].yuv, reference,
        "lossless refinement is not byte-exact"
    );
}
