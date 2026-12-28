//! The router answer fuzz (task rz2b step 6): the PCP, NAT-PMP and miniupnpd
//! answers are input from outside - lengths, opcodes, tags, a router claiming
//! another address - so the parsers take whatever comes. Every run throws
//! random and half-shaped answers at them for the minutes given; a panic or
//! an overflow is the find and stops the run.
//!
//! Run: `cargo run -p rhydesk-core --release --bin fuzz-router -- 10`
//! (10 minutes per parser).

use std::time::{Duration, Instant};

use rhydesk_core::router::{natpmp_parse_map, natpmp_parse_public, pcp_parse, upnp_control_url};

/// xorshift64*: the same numbers everywhere, no dependency, enough for
/// lengths and bytes.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let n = self.next();
            for shift in [0, 16, 32, 48] {
                out.push((n >> shift) as u8);
            }
        }
        out.truncate(len);
        out
    }
}

fn main() {
    let minutes: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10);
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);

    // PCP: answers around the 40-byte minimum, half with a valid version and
    // opcode so the parse reaches the external address and the mapped port.
    let end = Instant::now() + Duration::from_secs(minutes * 60);
    let mut runs = 0u64;
    while Instant::now() < end {
        let len = 36 + (rng.next() % 40) as usize;
        let mut answer = rng.bytes(len);
        if rng.next().is_multiple_of(2) {
            answer[0] = 2;
            answer[1] = 1;
        }
        let _ = pcp_parse(&answer);
        runs += 1;
    }
    println!("pcp: {runs} answers in {minutes} min");

    // NAT-PMP: the mapping answer (18 bytes) and the public answer (16),
    // lengths around the minimums, opcodes half valid.
    let end = Instant::now() + Duration::from_secs(minutes * 60);
    let mut runs = 0u64;
    while Instant::now() < end {
        let len = 14 + (rng.next() % 20) as usize;
        let mut map = rng.bytes(len);
        if rng.next().is_multiple_of(2) {
            map[1] = 1;
        }
        let _ = natpmp_parse_map(&map, 55332);
        let len = 12 + (rng.next() % 20) as usize;
        let mut public = rng.bytes(len);
        if rng.next().is_multiple_of(2) {
            public[1] = 0;
        }
        let _ = natpmp_parse_public(&public);
        runs += 2;
    }
    println!("natpmp: {runs} answers in {minutes} min");

    // miniupnpd description XML: random text, and text shaped around the
    // controlURL tag with junk after it, so the split meets missing, doubled
    // and unterminated tags.
    let end = Instant::now() + Duration::from_secs(minutes * 60);
    let mut runs = 0u64;
    while Instant::now() < end {
        let len = rng.next() as usize % 4096;
        let raw = rng.bytes(len);
        let _ = upnp_control_url(&String::from_utf8_lossy(&raw));
        let mut shaped = String::from("<root><controlURL>");
        let junk_len = rng.next() as usize % 64;
        let junk = rng.bytes(junk_len);
        shaped.push_str(&String::from_utf8_lossy(&junk));
        if rng.next().is_multiple_of(2) {
            shaped.push_str("</controlURL></root>");
        }
        let _ = upnp_control_url(&shaped);
        runs += 2;
    }
    println!("upnp: {runs} descriptions in {minutes} min");
}
