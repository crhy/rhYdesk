//! Issue #38: how sharp small text is, and how late a change arrives, with the
//! real encoder, the daemon's own pacing and a link of a given speed. Time is
//! stepped by hand; only the encoders run for real.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhydesk_daemon::desktop::{Clock, DesktopFrameSource, StillScreen, VIDEO_BITRATE_KBPS};
use rhydesk_daemon::protocol::{Frame, SessionRequest};
use rhydesk_daemon::source::FrameSource;
use rhydesk_session::{StreamCodec, VideoCodec, VideoDecoder, VideoEncoder};

const WIDTH: usize = 1920;
const HEIGHT: usize = 1080;
const TICK_MS: u64 = 33;

struct StepClock(Instant, AtomicU64);

impl Clock for StepClock {
    fn now(&self) -> Instant {
        self.0 + Duration::from_millis(self.1.load(Ordering::SeqCst))
    }
}

/// A terminal full of small text in four colours; `page` picks the text.
fn page(page: u32) -> Vec<u8> {
    let mut seed = 0x9E37_79B9u32.wrapping_mul(page + 1) | 1;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut image = [0x30, 0x2A, 0x28, 0xFF].repeat(WIDTH * HEIGHT);
    let colours = [
        [230, 230, 230],
        [80, 90, 255],
        [100, 230, 120],
        [255, 170, 80],
    ];
    for row in 0..HEIGHT / 12 {
        for column in 0..WIDTH / 8 {
            if random() % 3 == 0 {
                continue;
            }
            let colour = colours[(random() % 4) as usize];
            for y in 0..7 {
                let bits = random();
                for x in (0..5).filter(|x| bits >> x & 1 == 1) {
                    let at = ((row * 12 + y) * WIDTH + column * 8 + x) * 4;
                    image[at..at + 3].copy_from_slice(&colour);
                }
            }
        }
    }
    image
}

fn blink(image: &mut [u8]) {
    for y in 500..516 {
        for x in 400..402 {
            let at = (y * WIDTH + x) * 4;
            image[at..at + 3]
                .iter_mut()
                .for_each(|value| *value ^= 0xFF);
        }
    }
}

/// Brightness PSNR of the text, the part a person reads.
fn brightness(image: &[u8], shown: &[u8]) -> f64 {
    let sum: f64 = image
        .as_chunks::<4>()
        .0
        .iter()
        .zip(shown)
        .map(|(pixel, y)| {
            let [b, g, r] = [pixel[0], pixel[1], pixel[2]].map(f64::from);
            let wanted = 16.0 + (65.738 * r + 129.057 * g + 25.064 * b) / 256.0;
            (wanted - f64::from(*y)).powi(2)
        })
        .sum();
    10.0 * (255.0 * 255.0 / (sum / (WIDTH * HEIGHT) as f64).max(1e-9)).log10()
}

struct Outcome {
    /// Brightness PSNR one, two and four seconds after the page appeared.
    after: [f64; 3],
    /// The worst brightness between two and ten seconds.
    worst_later: f64,
    /// How late the cursor's blinks were on the viewer's screen, at most.
    latest_ms: u64,
    keyframes: usize,
}

/// Ten seconds of one page over a link of `link_kbps`, with a blinking cursor or perfectly still.
fn watch(mut encoder: VideoEncoder, codec: StreamCodec, link_kbps: u64, cursor: bool) -> Outcome {
    let clock = Arc::new(StepClock(Instant::now(), AtomicU64::new(0)));
    let source = DesktopFrameSource::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
    source.seed(VIDEO_BITRATE_KBPS);
    source.set_viewer_request(&SessionRequest::new(&["view".to_string()]));
    let mut decoder = VideoDecoder::new(codec).expect("a decoder");
    let mut image = page(1);
    let mut applied = VIDEO_BITRATE_KBPS;
    let mut sending: Option<(Frame, u64)> = None;
    let mut shown = Vec::new();
    let mut outcome = Outcome {
        after: [0.0; 3],
        worst_later: f64::INFINITY,
        latest_ms: 0,
        keyframes: 0,
    };
    let mut asked = 0;
    let mut still = StillScreen::default();
    for tick in 0..(10_000 / TICK_MS) {
        let now = tick * TICK_MS;
        if cursor && tick > 0 && tick % 15 == 0 {
            blink(&mut image);
        }
        if source.pacing().bitrate_kbps != applied {
            applied = source.pacing().bitrate_kbps;
            encoder.set_bitrate(applied).expect("a new bitrate");
            if std::env::var_os("SHOW_PACING").is_some() {
                eprint!("{now}:{applied} ");
            }
        }
        if source.stats().keyframes > asked {
            asked = source.stats().keyframes;
            encoder.request_keyframe();
        }
        if !source.link_is_busy() && still.wants(&image, tick == 0, false, false, clock.now()) {
            for packet in encoder.encode(now as i64, &image).expect("a frame") {
                outcome.keyframes += usize::from(packet.key);
                source.push(Frame::new(tick as u32, now, 1, 1, packet.data));
            }
        }
        // The link sends one frame after the other, as the session does.
        let mut budget = link_kbps * TICK_MS;
        loop {
            if sending.is_none() {
                sending = source.try_frame().map(|frame| {
                    let bits = frame.bytes.len() as u64 * 8;
                    (frame, bits)
                });
            }
            let Some((_, left)) = sending.as_mut() else {
                break;
            };
            let sent = budget.min(*left);
            *left -= sent;
            budget -= sent;
            if *left > 0 {
                break;
            }
            let (frame, _) = sending.take().expect("the frame just sent");
            if let Some(picture) = decoder.decode(&frame.bytes).ok().and_then(|mut d| d.pop()) {
                shown = picture.yuv;
            }
            if now > 2_000 {
                outcome.latest_ms = outcome
                    .latest_ms
                    .max(now + TICK_MS - u64::from(frame.seq) * TICK_MS);
            }
        }
        clock.1.fetch_add(TICK_MS, Ordering::SeqCst);
        if !shown.is_empty() && (tick % 10 == 0 || now + TICK_MS > 9_900) {
            let sharp = brightness(&image, &shown);
            for (slot, at) in [1_000, 2_000, 4_000].into_iter().enumerate() {
                if now <= at {
                    outcome.after[slot] = sharp;
                }
            }
            if now > 2_000 {
                outcome.worst_later = outcome.worst_later.min(sharp);
            }
        }
    }
    outcome
}

fn software() -> VideoEncoder {
    VideoEncoder::software(
        VideoCodec::Vp9,
        WIDTH as u32,
        HEIGHT as u32,
        VIDEO_BITRATE_KBPS,
    )
    .expect("a VP9 encoder")
}

fn report(name: &str, link: u64, seen: &Outcome) {
    eprintln!(
        "{name:5} {link:6} kbit/s: {:.0}, {:.0}, {:.0} dB after 1, 2, 4 s; worst later {:.0} dB; at most {} ms late; {} keyframes",
        seen.after[0], seen.after[1], seen.after[2], seen.worst_later, seen.latest_ms, seen.keyframes
    );
}

/// Before issue #38 the same screens gave 24 dB on the graphics card and as
/// little as 18 dB in software, at any link speed.
#[test]
fn text_gets_sharp_and_stays_sharp() {
    for link in [2_000, 10_000, 100_000] {
        let seen = watch(software(), StreamCodec::Vp9, link, true);
        report("VP9", link, &seen);
        assert_eq!(seen.keyframes, 1, "nothing asked for another keyframe");
        assert!(seen.worst_later > 45.0 || link == 2_000 && seen.after[2] > 45.0);
        if link > 2_000 {
            assert!(seen.latest_ms < 200, "{} ms late", seen.latest_ms);
        }
        match VideoEncoder::h264_nvenc(WIDTH as u32, HEIGHT as u32, VIDEO_BITRATE_KBPS) {
            Ok(encoder) => {
                let seen = watch(encoder, StreamCodec::H264, link, true);
                report("NVENC", link, &seen);
                assert_eq!(seen.keyframes, 1, "nothing asked for another keyframe");
                if link > 2_000 {
                    assert!(seen.after[1] > 33.0, "{:.0} dB after 2 s", seen.after[1]);
                    assert!(
                        seen.worst_later > 34.0,
                        "fell to {:.0} dB",
                        seen.worst_later
                    );
                    assert!(seen.latest_ms < 200, "{} ms late", seen.latest_ms);
                }
            }
            Err(error) => eprintln!("NVENC not measured: {error}"),
        }
    }
}

/// Issue #35 stops encoding a still screen. It may do so only once the text is
/// sharp: with one second of sharpening the graphics card stayed at 28 dB.
#[test]
fn a_still_page_is_sharp_before_the_stream_goes_quiet() {
    for link in [10_000, 100_000] {
        let seen = watch(software(), StreamCodec::Vp9, link, false);
        report("VP9", link, &seen);
        assert!(seen.worst_later > 45.0);
        match VideoEncoder::h264_nvenc(WIDTH as u32, HEIGHT as u32, VIDEO_BITRATE_KBPS) {
            Ok(encoder) => {
                let seen = watch(encoder, StreamCodec::H264, link, false);
                report("NVENC", link, &seen);
                assert!(
                    seen.worst_later > 34.0,
                    "stayed at {:.0} dB",
                    seen.worst_later
                );
            }
            Err(error) => eprintln!("NVENC not measured: {error}"),
        }
    }
}
