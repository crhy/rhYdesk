//! The events that drive peer status transitions (task rd05 step 2).

use crate::status::Path;

/// One fact the networking layer reports about a peer. The status model turns
/// these into status words using the injected clock (design section 04).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The peer answered with a valid authentication on this route.
    AuthenticatedResponse { path: Path },
    /// The peer sent an authenticated graceful shutdown.
    GracefulShutdown,
    /// A probe got no answer in time.
    ProbeTimeout,
    /// The peer answered with an authenticated denial.
    AuthenticatedDenial,
    /// The peer's key no longer matches the pinned identity.
    KeyMismatch,
    /// This machine launched, woke, or its network changed.
    LaunchOrWakeOrNetworkChange,
    /// There is no confirmed access grant for the peer yet.
    NoGrantYet,
}
