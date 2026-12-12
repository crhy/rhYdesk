//! Peer status model and probe scheduling for rhYdesk (design section 04,
//! "What the status means").
//!
//! The computer list shows a status in words for every peer. This crate gets
//! the rules exactly right with an injected clock; networking comes later and
//! drives it with [`Event`]s and probe outcomes.
//!
//! - [`Status`]: the seven words, their exact display strings, the route words
//!   and the Unreachable hint "No direct route from here."
//! - [`PeerStatus`] / [`PeerTable`]: the per-peer state machine and the list's
//!   counts. Online requires an authenticated response within 45 s; silence is
//!   never Offline; IdentityChanged is sticky until an explicit re-pair; the
//!   online count counts only verified Online peers.
//! - [`Scheduler`]: probe scheduling - visible peers first on launch, wake and
//!   network change (at most eight concurrent), 15 s jittered refresh of active
//!   peers, doubling backoff to five minutes for unreachable peers, and
//!   refresh-now overrides.

mod clock;
mod event;
mod peer;
mod rng;
mod scheduler;
mod status;
mod table;

pub use clock::{Clock, FakeClock, SystemClock};
pub use event::Event;
pub use peer::PeerStatus;
pub use rng::{Rng, SeededRng, SystemRng};
pub use scheduler::{
    Scheduler, BACKOFF_CAP, INITIAL_BACKOFF, MAX_CONCURRENT_PROBES, REFRESH_INTERVAL,
};
pub use status::{Path, Status, ONLINE_WINDOW};
pub use table::{PeerId, PeerTable};
