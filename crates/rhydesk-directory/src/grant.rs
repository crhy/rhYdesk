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
}
#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn unknown_scope_flags_are_rejected() {
        assert!(serde_json::from_str::<ScopeFlags>("[\"view\",\"admin\"]").is_err());
    }
}
