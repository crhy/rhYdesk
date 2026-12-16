//! The frame types every capture backend shares: BGRA pixels, a presentation
//! timestamp and the injected clock that produces it (task rd29). The X11
//! MIT-SHM capturer and the Windows GDI capturer both hand [`Frame`]s to the
//! daemon's encoder, so the types live outside either backend; timestamps come
//! from an injected [`TimestampSource`] so tests never sleep (AGENTS.md).

use std::time::Instant;

/// Where frame timestamps come from. Production uses [`SystemTimestamp`];
/// tests inject a deterministic source.
pub trait TimestampSource {
    /// Milliseconds for the next frame; must not block.
    fn timestamp_ms(&mut self) -> u64;
}

/// Wall-clock timestamps in milliseconds since the first frame.
#[derive(Default)]
pub struct SystemTimestamp {
    start: Option<Instant>,
}

impl TimestampSource for SystemTimestamp {
    fn timestamp_ms(&mut self) -> u64 {
        let start = *self.start.get_or_insert_with(Instant::now);
        start.elapsed().as_millis() as u64
    }
}

/// One captured screen: BGRA bytes (byte order B, G, R, A; the alpha byte is
/// 0 on 24-bit servers) and a presentation timestamp in milliseconds.
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub pts_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_clock_timestamps_never_go_backwards() {
        let mut clock = SystemTimestamp::default();
        let first = clock.timestamp_ms();
        let second = clock.timestamp_ms();
        assert!(
            second >= first,
            "timestamps went backwards: {second} < {first}"
        );
    }

    #[test]
    fn a_frame_carries_its_pixels_and_timestamp() {
        let frame = Frame {
            data: &[0x00, 0x00, 0xFF, 0x00],
            pts_ms: 42,
        };
        assert_eq!(frame.pts_ms, 42);
        assert_eq!(frame.data, &[0x00, 0x00, 0xFF, 0x00]);
    }
}
