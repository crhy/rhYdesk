//! Capture-pipeline bench for task tr2: time the screen grab, the still-screen
//! compare/copy, the BGRA conversion (software) or the upload into the encoder
//! (NVENC), and the codec pass, per frame at 1080p and 1440p, plus the CPU each
//! frame costs. Runs on private Xvfb servers, never the real display.
//!
//! Run with `cargo bench -p rhydesk-daemon --bench pipeline`. The workspace gate
//! (`cargo test`) compiles it but does not run it.

use rhydesk_daemon::desktop::StillScreen;
use rhydesk_session::codec::VideoEncoder;
use rhydesk_session::encode::VideoCodec;
use rhydesk_session::xvfb::{fill_rect, init_x_threads, TestConn, Xvfb};
use rhydesk_session::Capturer;
use std::time::{Duration, Instant};

const FRAMES: usize = 180;
const IDLE_FRAMES: usize = 200;
const BITRATE_KBPS: u32 = 8_000;
const BLOCK: i32 = 200;

fn cpu_seconds() -> f64 {
    let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
    // SAFETY: usage is a valid out-pointer to a zeroed rusage.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let u = usage.ru_utime;
    let s = usage.ru_stime;
    u.tv_sec as f64 + u.tv_usec as f64 / 1e6 + s.tv_sec as f64 + s.tv_usec as f64 / 1e6
}

fn pct(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    values[((values.len() - 1) as f64 * p).round() as usize]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

#[derive(Default)]
struct Stage {
    capture: Vec<f64>,
    compare: Vec<f64>,
    convert: Vec<f64>,
    copy: Vec<f64>,
    encode: Vec<f64>,
}

fn run_resolution(width: u32, height: u32, nvenc: bool) {
    let label = if nvenc { "NVENC H264" } else { "VP8 software" };
    let Some(xvfb) = Xvfb::start_unlocked_at(width, height) else {
        eprintln!("{width}x{height} {label}: no Xvfb, skipped");
        return;
    };
    let conn = TestConn::open(&xvfb.display).expect("the host display answers");
    let mut capturer = Capturer::new(Some(&xvfb.display)).expect("the capturer opens");
    let mut encoder = if nvenc {
        VideoEncoder::h264_nvenc(width, height, BITRATE_KBPS).expect("NVENC opens")
    } else {
        VideoEncoder::software(VideoCodec::Vp8, width, height, BITRATE_KBPS).expect("VP8 opens")
    };
    let mut still = StillScreen::default();
    let mut stage = Stage::default();
    // Task tr2's A/B: RHYDESK_STILL_MEMCMP=1 forces the old whole-frame
    // comparison instead of trusting the damage signal.
    let force_memcmp = std::env::var_os("RHYDESK_STILL_MEMCMP").is_some();

    for tick in 0..8u32 {
        let x = (tick as i32 * 37) % (width as i32 - BLOCK);
        fill_rect(&conn, x, 100, BLOCK as u32, BLOCK as u32, 0x40_A0_E0);
        let frame = capturer.frame().expect("a warm-up frame");
        let _ = encoder
            .encode(frame.pts_ms as i64, frame.data)
            .expect("a warm-up encode");
    }

    let cpu_before = cpu_seconds();
    let wall_started = Instant::now();
    for tick in 0..FRAMES as u32 {
        let x = (tick as i32 * 53) % (width as i32 - BLOCK);
        fill_rect(&conn, x, 120, BLOCK as u32, BLOCK as u32, 0x30_C0_F0);

        let changed = capturer.screen_changed();
        let trusted = capturer.change_tracking() && !force_memcmp;

        let capture_started = Instant::now();
        let frame = capturer.frame().expect("a frame");
        let capture = capture_started.elapsed();

        let compare_started = Instant::now();
        let encode_it = still.wants(frame.data, tick == 0, changed, trusted, Instant::now());
        let compare = compare_started.elapsed();
        if !encode_it {
            continue;
        }

        let (packets, convert, encode) = encoder
            .encode_timed(frame.pts_ms as i64, frame.data)
            .expect("an encode");
        stage.capture.push(ms(capture));
        stage.compare.push(ms(compare));
        if nvenc {
            // NVENC has no I420 conversion: its convert stage is the upload.
            stage.convert.push(0.0);
            stage.copy.push(ms(convert));
        } else {
            stage.convert.push(ms(convert));
            stage.copy.push(0.0);
        }
        stage.encode.push(ms(encode));
        let _ = packets.len();
    }
    let wall = wall_started.elapsed();
    let cpu = cpu_seconds() - cpu_before;

    // Idle: the screen stops changing. A settled screen is not grabbed, so the
    // per-frame CPU must be near nothing (the daemon's idle cost).
    let cpu_idle_before = cpu_seconds();
    let idle_started = Instant::now();
    let mut idle_encodes = 0usize;
    for _ in 0..IDLE_FRAMES {
        let changed = capturer.screen_changed();
        if !changed {
            continue;
        }
        let trusted = capturer.change_tracking() && !force_memcmp;
        let frame = capturer.frame().expect("an idle frame");
        if still.wants(frame.data, false, changed, trusted, Instant::now()) {
            let _ = encoder
                .encode(frame.pts_ms as i64, frame.data)
                .expect("an idle encode");
            idle_encodes += 1;
        }
    }
    let idle_wall = idle_started.elapsed();
    let idle_cpu = cpu_seconds() - cpu_idle_before;

    println!("\n== {width}x{height} {label}",);
    println!(
        "active  capture p50 {:>6.2} p95 {:>6.2} | compare p50 {:>6.2} p95 {:>6.2} | convert p50 {:>6.2} p95 {:>6.2} | upload p50 {:>6.2} p95 {:>6.2} | encode p50 {:>6.2} p95 {:>6.2}  (ms)",
        pct(&mut stage.capture, 0.5),
        pct(&mut stage.capture, 0.95),
        pct(&mut stage.compare, 0.5),
        pct(&mut stage.compare, 0.95),
        pct(&mut stage.convert, 0.5),
        pct(&mut stage.convert, 0.95),
        pct(&mut stage.copy, 0.5),
        pct(&mut stage.copy, 0.95),
        pct(&mut stage.encode, 0.5),
        pct(&mut stage.encode, 0.95),
    );
    println!(
        "active  wall/frame {:>6.2} ms | CPU/frame {:>6.2} ms | {} frames in {:.2} s",
        ms(wall) / FRAMES as f64,
        cpu * 1e3 / FRAMES as f64,
        FRAMES,
        wall.as_secs_f64()
    );
    println!(
        "idle    wall/frame {:>6.2} ms | CPU/frame {:>6.2} ms | {} encodes in {} idle frames",
        ms(idle_wall) / IDLE_FRAMES as f64,
        idle_cpu * 1e3 / IDLE_FRAMES as f64,
        idle_encodes,
        IDLE_FRAMES
    );
}

fn main() {
    init_x_threads();
    for &(width, height) in &[(1920u32, 1080u32), (2560u32, 1440u32)] {
        run_resolution(width, height, true);
        run_resolution(width, height, false);
    }
}
