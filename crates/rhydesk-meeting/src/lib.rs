//! The meeting point (design [direct-p2p.md](../../../docs/design/direct-p2p.md)
//! §6.4): two paired computers find each other again after an address change,
//! with no helper, through a small sealed note in the BitTorrent mainline DHT.
//!
//! Built and tested, and OFF until rhY decides otherwise: while it is off, not
//! one packet leaves for it. The note, the keys and the DHT client live here;
//! the daemon starts the client only when the setting is on.

pub mod client;
pub mod meeting;
