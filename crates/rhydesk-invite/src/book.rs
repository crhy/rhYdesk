use std::collections::HashMap;
use std::sync::Mutex;

use rand_core::{OsRng, RngCore};
use rhydesk_identity::Identity;
use thiserror::Error;

use crate::clock::Clock;
use crate::invitation::{
    Invitation, InvitationId, IssueSpec, ID_LEN, MAX_EXPIRY_SECS, MAX_HINTS, MAX_NAME_CHARS,
    SECRET_LEN,
};

/// Errors while issuing an invitation.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum IssueError {
    #[error("display name has {0} characters, over the {MAX_NAME_CHARS}-character limit")]
    NameTooLong(usize),
    #[error("invitation has {0} endpoint hints, over the {MAX_HINTS} limit")]
    TooManyHints(usize),
    #[error("expiry is {0} seconds, over the {MAX_EXPIRY_SECS}-second limit")]
    ExpiryTooLong(u16),
}

/// Errors while redeeming an invitation on the host.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum RedeemError {
    /// The ID is unknown to this book: never issued here, cancelled by
    /// [`InvitationBook::regenerate`], or left behind by a host restart.
    #[error("invitation is unknown or was cancelled")]
    Cancelled,
    /// A second redeem of the same ID; `consume` is atomic, so exactly one
    /// claimant wins.
    #[error("invitation was already redeemed")]
    AlreadyRedeemed,
    /// More than `expires_in_secs` passed on the injected monotonic clock.
    #[error("invitation expired {elapsed_secs} s after issue (limit {expires_in_secs} s)")]
    Expired {
        /// Seconds elapsed since issue.
        elapsed_secs: u64,
        /// The invitation's expiry limit.
        expires_in_secs: u16,
    },
}

struct LiveEntry {
    invitation: Invitation,
    issued_at_secs: u64,
    redeemed: bool,
}

struct BookState {
    issue_counter: u64,
    live: HashMap<InvitationId, LiveEntry>,
}

/// The host's book of outstanding invitations (design sections 03 and 08).
///
/// [`InvitationBook::consume`] is atomic: the expiry check and the mark-as-
/// redeemed happen under one lock, so two simultaneous claims of the same ID
/// yield exactly one success. A fresh book (a host restart, a new clock
/// epoch) holds nothing: every outstanding invitation from a previous run is
/// cancelled. [`InvitationBook::regenerate`] cancels every outstanding
/// invitation at once and returns a fresh one; the "Are you sure?" dialog is
/// the app's job, and this API takes effect immediately when called.
pub struct InvitationBook {
    state: Mutex<BookState>,
}

impl InvitationBook {
    /// An empty book; the issue counter starts at zero.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(BookState {
                issue_counter: 0,
                live: HashMap::new(),
            }),
        }
    }

    /// Issue a fresh invitation: a random ID and pairing secret from the OS
    /// random source, stamped with the issue counter, recorded as live and
    /// issued on the injected clock.
    pub fn issue(
        &self,
        identity: &Identity,
        clock: &dyn Clock,
        spec: &IssueSpec,
    ) -> Result<Invitation, IssueError> {
        check_limits(spec)?;
        let mut state = self.lock();
        issue_locked(&mut state, identity, clock, spec)
    }

    /// Cancel every outstanding invitation at once and issue a fresh one
    /// (design section 08, "Instant revoke and new QR"). Redeeming any older
    /// invitation then fails with [`RedeemError::Cancelled`].
    pub fn regenerate(
        &self,
        identity: &Identity,
        clock: &dyn Clock,
        spec: &IssueSpec,
    ) -> Result<Invitation, IssueError> {
        check_limits(spec)?;
        let mut state = self.lock();
        state.live.clear();
        issue_locked(&mut state, identity, clock, spec)
    }

    /// Redeem an invitation atomically. Exactly one of two simultaneous
    /// claims succeeds; a second claim of the same ID gets
    /// [`RedeemError::AlreadyRedeemed`]. Expiry runs on the injected clock;
    /// a clock that moved backwards (a new epoch) reads as expired.
    pub fn consume(&self, id: &InvitationId, clock: &dyn Clock) -> Result<Invitation, RedeemError> {
        let mut state = self.lock();
        let entry = state.live.get_mut(id).ok_or(RedeemError::Cancelled)?;
        if entry.redeemed {
            return Err(RedeemError::AlreadyRedeemed);
        }
        let elapsed_secs = clock.now_secs().wrapping_sub(entry.issued_at_secs);
        if elapsed_secs > u64::from(entry.invitation.expires_in_secs()) {
            return Err(RedeemError::Expired {
                elapsed_secs,
                expires_in_secs: entry.invitation.expires_in_secs(),
            });
        }
        entry.redeemed = true;
        Ok(entry.invitation.clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BookState> {
        self.state.lock().expect("invitation book lock poisoned")
    }
}

impl Default for InvitationBook {
    fn default() -> Self {
        Self::new()
    }
}

fn check_limits(spec: &IssueSpec) -> Result<(), IssueError> {
    let name_chars = spec.display_name.chars().count();
    if name_chars > MAX_NAME_CHARS {
        return Err(IssueError::NameTooLong(name_chars));
    }
    if spec.hints.len() > MAX_HINTS {
        return Err(IssueError::TooManyHints(spec.hints.len()));
    }
    if spec.expires_in_secs > MAX_EXPIRY_SECS {
        return Err(IssueError::ExpiryTooLong(spec.expires_in_secs));
    }
    Ok(())
}

fn issue_locked(
    state: &mut BookState,
    identity: &Identity,
    clock: &dyn Clock,
    spec: &IssueSpec,
) -> Result<Invitation, IssueError> {
    let mut id_bytes = [0u8; ID_LEN];
    OsRng.fill_bytes(&mut id_bytes);
    let mut secret = [0u8; SECRET_LEN];
    OsRng.fill_bytes(&mut secret);
    state.issue_counter += 1;
    let invitation = Invitation::from_parts(
        spec,
        state.issue_counter,
        InvitationId::from_bytes(id_bytes),
        secret,
        identity.public_key(),
    );
    state.live.insert(
        *invitation.id(),
        LiveEntry {
            issued_at_secs: clock.now_secs(),
            redeemed: false,
            invitation: invitation.clone(),
        },
    );
    Ok(invitation)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::sync::Arc;

    use rhydesk_identity::Identity;

    use super::*;
    use crate::clock::FakeClock;
    use crate::invitation::{EndpointHint, Mode, Permissions};

    fn spec() -> IssueSpec {
        IssueSpec {
            mode: Mode::Quick,
            display_name: "Studio PC".to_string(),
            hints: vec![EndpointHint::new(IpAddr::from([192, 168, 1, 20]), 21000)],
            expires_in_secs: 300,
            permissions: Permissions::VIEW | Permissions::CONTROL,
        }
    }

    #[test]
    fn consume_returns_the_issued_invitation() {
        let book = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(1000);
        let issued = book.issue(&identity, &clock, &spec()).unwrap();
        let redeemed = book.consume(issued.id(), &clock).unwrap();
        assert_eq!(redeemed, issued);
        assert_eq!(redeemed.issue_counter(), 1);
        assert_eq!(redeemed.host_public_key(), &identity.public_key());
    }

    #[test]
    fn invitation_expires_at_301_seconds() {
        let book = InvitationBook::new();
        let book2 = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(0);
        let issued = book.issue(&identity, &clock, &spec()).unwrap();
        let issued2 = book2.issue(&identity, &clock, &spec()).unwrap();
        // Exactly 300 s after issue is still valid.
        clock.set(300);
        assert!(book.consume(issued.id(), &clock).is_ok());
        // One second later it is expired.
        clock.set(301);
        assert_eq!(
            book2.consume(issued2.id(), &clock),
            Err(RedeemError::Expired {
                elapsed_secs: 301,
                expires_in_secs: 300,
            })
        );
    }

    #[test]
    fn expiry_over_300_seconds_is_rejected_at_issue() {
        let book = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(0);
        let mut too_late = spec();
        too_late.expires_in_secs = 301;
        assert_eq!(
            book.issue(&identity, &clock, &too_late),
            Err(IssueError::ExpiryTooLong(301))
        );
    }

    #[test]
    fn display_name_over_64_chars_is_rejected() {
        let book = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(0);
        let mut too_long = spec();
        too_long.display_name = "n".repeat(65);
        assert_eq!(
            book.issue(&identity, &clock, &too_long),
            Err(IssueError::NameTooLong(65))
        );
    }

    #[test]
    fn too_many_hints_is_rejected() {
        let book = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(0);
        let mut crowded = spec();
        crowded.hints = (0..9)
            .map(|i| EndpointHint::new(IpAddr::from([10, 0, 0, u8::try_from(i).unwrap()]), 21000))
            .collect();
        assert_eq!(
            book.issue(&identity, &clock, &crowded),
            Err(IssueError::TooManyHints(9))
        );
    }

    #[test]
    fn replayed_id_is_rejected_after_consume() {
        let book = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(0);
        let issued = book.issue(&identity, &clock, &spec()).unwrap();
        assert!(book.consume(issued.id(), &clock).is_ok());
        assert_eq!(
            book.consume(issued.id(), &clock),
            Err(RedeemError::AlreadyRedeemed)
        );
    }

    #[test]
    fn unknown_id_is_cancelled() {
        let book = InvitationBook::new();
        let clock = FakeClock::new(0);
        let stranger = InvitationId::from_bytes([9; ID_LEN]);
        assert_eq!(book.consume(&stranger, &clock), Err(RedeemError::Cancelled));
    }

    #[test]
    fn regenerate_cancels_all_older_invitations() {
        let book = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(0);
        let first = book.issue(&identity, &clock, &spec()).unwrap();
        let second = book.issue(&identity, &clock, &spec()).unwrap();
        let fresh = book.regenerate(&identity, &clock, &spec()).unwrap();
        assert_eq!(
            book.consume(first.id(), &clock),
            Err(RedeemError::Cancelled)
        );
        assert_eq!(
            book.consume(second.id(), &clock),
            Err(RedeemError::Cancelled)
        );
        assert!(book.consume(fresh.id(), &clock).is_ok());
        assert_eq!(fresh.issue_counter(), 3);
    }

    #[test]
    fn host_restart_cancels_outstanding_invitations() {
        let identity = Identity::generate();
        let clock = FakeClock::new(500);
        let before = InvitationBook::new();
        let issued = before.issue(&identity, &clock, &spec()).unwrap();
        // A restart: a fresh book and a fresh clock epoch.
        let after = InvitationBook::new();
        assert_eq!(
            after.consume(issued.id(), &clock),
            Err(RedeemError::Cancelled)
        );
        // The old book still holds it.
        assert!(before.consume(issued.id(), &clock).is_ok());
    }

    #[test]
    fn two_simultaneous_claims_yield_exactly_one_success() {
        let book = Arc::new(InvitationBook::new());
        let identity = Identity::generate();
        let clock = Arc::new(FakeClock::new(0));
        let issued = book.issue(&identity, &*clock, &spec()).unwrap();
        let id = *issued.id();
        let mut handles = Vec::new();
        for _ in 0..2 {
            let book = Arc::clone(&book);
            let clock = Arc::clone(&clock);
            handles.push(std::thread::spawn(move || {
                book.consume(&id, &*clock).is_ok()
            }));
        }
        let results: Vec<bool> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|&&ok| ok).count(), 1);
    }

    #[test]
    fn issued_ids_and_secrets_are_unique() {
        let book = InvitationBook::new();
        let identity = Identity::generate();
        let clock = FakeClock::new(0);
        let first = book.issue(&identity, &clock, &spec()).unwrap();
        let second = book.issue(&identity, &clock, &spec()).unwrap();
        assert_ne!(first.id(), second.id());
        assert_ne!(first.pairing_secret(), second.pairing_secret());
    }
}
