use rhydesk_identity::DeviceId;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One capability a grant can carry (design section 06: screen viewing,
/// pointer and keyboard input, and separately approved clipboard text).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScopeFlag {
    View,
    Control,
    Clipboard,
}

/// The scope a grant allows: any combination of [`ScopeFlag`]s.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct ScopeFlags(u8);

impl ScopeFlags {
    /// No capabilities.
    pub const EMPTY: Self = Self(0);
    /// Screen viewing.
    pub const VIEW: Self = Self(1);
    /// Pointer and keyboard input.
    pub const CONTROL: Self = Self(2);
    /// Clipboard text, separately approved and session-scoped.
    pub const CLIPBOARD: Self = Self(4);

    /// The flags carrying the union of `flags`.
    pub fn from_flags(flags: impl IntoIterator<Item = ScopeFlag>) -> Self {
        let mut bits = 0u8;
        for flag in flags {
            bits |= match flag {
                ScopeFlag::View => Self::VIEW.0,
                ScopeFlag::Control => Self::CONTROL.0,
                ScopeFlag::Clipboard => Self::CLIPBOARD.0,
            };
        }
        Self(bits)
    }

    /// The flags carried by both `self` and `other`: the intersection of two
    /// scopes. A running session's rights are the intersection of the current
    /// grant, the client's request and the host's decision (task rd21).
    pub fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Whether `flag` is part of the scope.
    pub fn has(&self, flag: ScopeFlag) -> bool {
        let bit = match flag {
            ScopeFlag::View => Self::VIEW.0,
            ScopeFlag::Control => Self::CONTROL.0,
            ScopeFlag::Clipboard => Self::CLIPBOARD.0,
        };
        self.0 & bit != 0
    }

    /// The set flags in canonical order (View, Control, Clipboard).
    pub fn flags(&self) -> Vec<ScopeFlag> {
        [ScopeFlag::View, ScopeFlag::Control, ScopeFlag::Clipboard]
            .into_iter()
            .filter(|flag| self.has(*flag))
            .collect()
    }

    /// Whether no capability is granted.
    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }

    /// The raw scope bits (View 1, Control 2, Clipboard 4).
    pub fn bits(self) -> u8 {
        self.0
    }
}

impl Serialize for ScopeFlags {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.flags().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ScopeFlags {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let flags = Vec::<ScopeFlag>::deserialize(deserializer)?;
        Ok(Self::from_flags(flags))
    }
}

/// An inbound grant: who may connect here (design section 06, "Records and
/// recovery": stored separately from the outgoing computer list). Stored in
/// `access.json`.
///
/// `subject_name` is the client's name at approval time, so the "Are you
/// sure?" revoke dialog can name the affected clients without reading the
/// outgoing list. Revocation is immediate: [`crate::Access::revoke`] marks
/// `revoked` and the next [`crate::Access::authorize`] check fails.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Grant {
    pub(crate) issuer: DeviceId,
    pub(crate) subject: DeviceId,
    pub(crate) subject_name: String,
    pub(crate) scope: ScopeFlags,
    pub(crate) expiry: Option<u64>,
    pub(crate) revoked: bool,
    /// Unattended access: until this Unix second the host serves this
    /// controller without the consent prompt (design 06: "Unattended control
    /// requires a separate local administrator confirmation per controller, an
    /// explicit expiry choice and a working protected key store"). The window
    /// is that explicit expiry: it always has an end, and never outlasts the
    /// grant's own expiry. When it ends the device is asked again - it does
    /// not lose access. Only [`crate::GrantStore::set_unattended`] writes it;
    /// absent in files written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unattended_until: Option<u64>,
    /// Standing access (issue #39: a valid QR code is the permission): the
    /// host approved at QR pairing and serves the device without the consent
    /// prompt until the grant is revoked or expires. Only
    /// [`crate::GrantStore::issue_standing`] writes it; absent in files
    /// written before it existed.
    #[serde(default, skip_serializing_if = "crate::grant::standing_unset")]
    pub(crate) standing: bool,
    /// The phone that passed this grant on (issue #39): the device ID of the
    /// phone whose standing grant carried the ticket. `None` for a grant the
    /// host paired directly; absent in files written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) via: Option<DeviceId>,
}

/// Whether a standing flag is unset, so it is not written and older readers
/// see the same file.
pub fn standing_unset(value: &bool) -> bool {
    !value
}

impl Grant {
    /// The device that issued (approved) the grant.
    pub fn issuer(&self) -> DeviceId {
        self.issuer
    }

    /// The device ID the grant allows to connect.
    pub fn subject(&self) -> DeviceId {
        self.subject
    }

    /// The client's name at approval time.
    pub fn subject_name(&self) -> &str {
        &self.subject_name
    }

    /// The allowed capabilities.
    pub fn scope(&self) -> ScopeFlags {
        self.scope
    }

    /// The expiry in Unix seconds; `None` means the grant does not expire.
    pub fn expiry(&self) -> Option<u64> {
        self.expiry
    }

    /// Whether the grant was revoked.
    pub fn is_revoked(&self) -> bool {
        self.revoked
    }

    /// The end of the unattended window in Unix seconds, if one was approved.
    pub fn unattended_until(&self) -> Option<u64> {
        self.unattended_until
    }

    /// Whether the grant is standing (issue #39): approved at QR pairing, so
    /// the host serves it without the consent prompt until revoked or expired.
    pub fn is_standing(&self) -> bool {
        self.standing
    }

    /// The phone that passed this grant on, if any (issue #39).
    pub fn via(&self) -> Option<DeviceId> {
        self.via
    }

    /// Whether the host may serve this controller without asking at `now`:
    /// the grant is live, an unattended window was approved, and neither the
    /// window nor the grant (when it expires) has run out.
    pub fn is_unattended_at(&self, now: u64) -> bool {
        if self.revoked {
            return false;
        }
        let Some(until) = self.unattended_until else {
            return false;
        };
        now < until && self.expiry.is_none_or(|expiry| now < expiry)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_identity::DeviceId;

    #[test]
    fn scope_flags_combine_and_serialize_as_canonical_names() {
        let flags = ScopeFlags::from_flags([ScopeFlag::Clipboard, ScopeFlag::View]);
        assert!(flags.has(ScopeFlag::View));
        assert!(flags.has(ScopeFlag::Clipboard));
        assert!(!flags.has(ScopeFlag::Control));
        assert_eq!(flags.flags(), vec![ScopeFlag::View, ScopeFlag::Clipboard]);

        let json = serde_json::to_string(&flags).unwrap();
        assert_eq!(json, "[\"view\",\"clipboard\"]");
        let restored: ScopeFlags = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, flags);

        assert!(ScopeFlags::EMPTY.is_empty());
        assert!(!ScopeFlags::VIEW.is_empty());
    }

    #[test]
    fn intersect_keeps_only_the_shared_flags() {
        let grant = ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]);
        let request = ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]);
        let decision = ScopeFlags::from_flags([ScopeFlag::View]);
        let rights = grant.intersect(request).intersect(decision);
        assert_eq!(rights, ScopeFlags::VIEW);
        assert!(!rights.has(ScopeFlag::Control));
        // A scope the decision withheld shrinks the rights to nothing.
        let withheld = grant
            .intersect(request)
            .intersect(ScopeFlags::from_flags([ScopeFlag::Clipboard]));
        assert_eq!(withheld, ScopeFlags::EMPTY);
        assert_eq!(
            ScopeFlags::VIEW.intersect(ScopeFlags::EMPTY),
            ScopeFlags::EMPTY
        );
    }

    fn grant(expiry: Option<u64>, unattended_until: Option<u64>, revoked: bool) -> Grant {
        let id = DeviceId::from_public_key(&[7; 32]);
        Grant {
            issuer: id,
            subject: id,
            subject_name: "Road".to_string(),
            scope: ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]),
            expiry,
            revoked,
            unattended_until,
            standing: false,
            via: None,
        }
    }

    #[test]
    fn unattended_works_on_a_grant_that_never_expires_until_its_window_ends() {
        let g = grant(None, Some(2_000), false);
        assert!(g.is_unattended_at(1_000));
        assert!(!g.is_unattended_at(2_000));
    }

    #[test]
    fn unattended_ends_at_its_window_or_the_grant_expiry() {
        let g = grant(Some(3_000), Some(2_000), false);
        assert!(g.is_unattended_at(1_999));
        assert!(!g.is_unattended_at(2_000));
        let g = grant(Some(1_500), Some(2_000), false);
        assert!(!g.is_unattended_at(1_500));
    }

    #[test]
    fn a_revoked_grant_is_never_unattended() {
        assert!(!grant(Some(3_000), Some(2_000), true).is_unattended_at(1_000));
    }

    #[test]
    fn a_grant_without_an_unattended_window_always_asks() {
        assert!(!grant(Some(3_000), None, false).is_unattended_at(1_000));
    }

    #[test]
    fn grants_written_before_unattended_existed_still_load() {
        let id = DeviceId::from_public_key(&[7; 32]);
        let json = format!(
            r#"{{"issuer":"{id}","subject":"{id}","subject_name":"Road","scope":["view"],"expiry":null,"revoked":false}}"#
        );
        let g: Grant = serde_json::from_str(&json).unwrap();
        assert_eq!(g.unattended_until(), None);
        // And an unset window is not written, so older readers see the same file.
        assert!(!serde_json::to_string(&g).unwrap().contains("unattended"));
    }

    #[test]
    fn grants_written_before_standing_existed_still_load() {
        // Issue #39: standing and via are absent in old files and load as unset.
        let id = DeviceId::from_public_key(&[7; 32]);
        let json = format!(
            r#"{{"issuer":"{id}","subject":"{id}","subject_name":"Road","scope":["view"],"expiry":null,"revoked":false}}"#
        );
        let g: Grant = serde_json::from_str(&json).unwrap();
        assert!(!g.is_standing());
        assert_eq!(g.via(), None);
        // And unset fields are not written, so older readers see the same file.
        let written = serde_json::to_string(&g).unwrap();
        assert!(!written.contains("standing"));
        assert!(!written.contains("via"));
    }

    #[test]
    fn a_standing_grant_round_trips_with_the_phone_that_passed_it_on() {
        let id = DeviceId::from_public_key(&[7; 32]);
        let phone = DeviceId::from_public_key(&[9; 32]);
        let g = Grant {
            issuer: id,
            subject: id,
            subject_name: "Road".to_string(),
            scope: ScopeFlags::VIEW,
            expiry: None,
            revoked: false,
            unattended_until: None,
            standing: true,
            via: Some(phone),
        };
        let json = serde_json::to_string(&g).unwrap();
        assert!(json.contains("\"standing\":true"), "{json}");
        let restored: Grant = serde_json::from_str(&json).unwrap();
        assert!(restored.is_standing());
        assert_eq!(restored.via(), Some(phone));
    }

    #[test]
    fn unknown_scope_flags_are_rejected() {
        assert!(serde_json::from_str::<ScopeFlags>("[\"view\",\"admin\"]").is_err());
    }
}
