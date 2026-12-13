//! LAN discovery for rhYdesk (design section 04, "Find a route").
//!
//! While a share window is open, a host advertises ONLY a rotating opaque
//! invitation identifier over mDNS/DNS-SD on chosen interfaces: a value
//! derived by HKDF-SHA-256 from the invitation's pairing secret and the
//! current five-minute window, so it changes every five minutes, reveals
//! nothing about the machine, and can only be matched by someone holding the
//! secret. Paired machines discover one another the same way with rotating
//! pair-specific tokens derived from their shared secret and bound to their
//! pair of public keys. Names, keys and device IDs are never advertised in
//! the clear: the announcement record has no field that could carry them.
//!
//! When multicast is blocked, discovery falls back to explicit user-supplied
//! addresses ([`with_explicit_fallback`], and the CLI's `--host`).
//!
//! The wire is abstracted behind [`Bus`]: [`MdnsWire`] runs real mDNS via the
//! `mdns-sd` crate (restricting to chosen interfaces), and [`LoopbackBus`] is
//! an in-process bus with multicast-loopback semantics so tests run two
//! responders without a network and without sleeps. Time comes from an
//! injected [`Clock`]; tests never sleep.

mod announce;
mod bus;
mod clock;
mod discover;
mod mdns;
mod record;
mod token;

pub use announce::{AnnounceSpec, Announcer};
pub use bus::{Bus, DiscoveryError, LoopbackBus};
pub use clock::{Clock, FakeClock, SystemClock};
pub use discover::{discover_peers, discover_sharing, with_explicit_fallback, PeerHit};
pub use mdns::MdnsWire;
pub use record::{
    parse_txt, Discovered, ParsedTxt, Record, RecordError, Source, MAX_PAIR_TOKENS, MAX_TXT_BYTES,
    SERVICE_TYPE, TXT_VERSION,
};
pub use token::{
    invitation_identifier, invitation_matches, pair_matches, pair_token, Token, KEY_LEN,
    ROTATION_SECS, SECRET_LEN, TOKEN_LEN,
};
