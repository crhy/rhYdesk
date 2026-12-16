//! The consent decision (task rd12, design 06 "Host authority"): every new
//! session asks the host Deny / View only / Allow control, and no answer
//! within [`CONSENT_TIMEOUT_SECS`] denies. The names on the wire are the
//! canonical scope names `view`, `control`, `clipboard`; the decision never
//! grants clipboard (that lands with the Flutter UI, rd15).

use rhydesk_directory::{ScopeFlag, ScopeFlags};

use crate::DaemonError;

/// Seconds a host may take to answer the consent prompt before it denies. The
/// constant lives in the portable core so the controller waits the same window.
pub use rhydesk_core::protocol::CONSENT_TIMEOUT_SECS;

/// One connection asking for a session scope. The name and fingerprint come
/// from the local inbound list, never from remote input.
#[derive(Clone, Debug)]
pub struct ConsentRequest {
    /// The device's name from the local inbound list.
    pub name: String,
    /// The short fingerprint of the device, for the prompt.
    pub fingerprint: String,
    /// The scope names the controller requested, in canonical order.
    pub requested: Vec<String>,
}

/// What the host answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsentAnswer {
    /// Refused; the reason.
    Denied { reason: String },
    /// Approved for viewing only.
    ViewOnly,
    /// Approved for viewing and control.
    AllowControl,
}

/// The decided scope for one session. Denied decisions carry an empty scope
/// and a reason.
#[derive(Clone, Debug)]
pub struct ConsentDecision {
    /// The granted scope flags (empty when denied).
    pub scope: ScopeFlags,
    /// The granted scope names (empty when denied).
    pub granted: Vec<String>,
    /// Why the request was denied, when it was.
    pub reason: Option<String>,
}

impl ConsentDecision {
    /// Whether the decision denies the session.
    pub fn is_denied(&self) -> bool {
        self.scope.is_empty()
    }

    /// An approved decision for the given flags.
    pub fn approved(scope: ScopeFlags) -> Self {
        Self {
            granted: scope_names(scope),
            scope,
            reason: None,
        }
    }

    /// A denied decision with the reason.
    pub fn denied(reason: impl Into<String>) -> Self {
        Self {
            scope: ScopeFlags::EMPTY,
            granted: Vec::new(),
            reason: Some(reason.into()),
        }
    }
}

/// The decision for one answer. `None` means no answer arrived in time, which
/// denies: the timeout rule of task rd12, checked here without sleeping.
pub fn resolve_consent(answer: Option<ConsentAnswer>) -> ConsentDecision {
    match answer {
        None => ConsentDecision::denied(format!("no answer within {CONSENT_TIMEOUT_SECS} s")),
        Some(ConsentAnswer::Denied { reason }) => ConsentDecision::denied(reason),
        Some(ConsentAnswer::ViewOnly) => ConsentDecision::approved(ScopeFlags::VIEW),
        Some(ConsentAnswer::AllowControl) => ConsentDecision::approved(ScopeFlags::from_flags([
            ScopeFlag::View,
            ScopeFlag::Control,
        ])),
    }
}

/// The canonical scope names in flag order, for display and wire messages.
pub fn scope_names(scope: ScopeFlags) -> Vec<String> {
    scope
        .flags()
        .into_iter()
        .map(|flag| match flag {
            ScopeFlag::View => "view".to_string(),
            ScopeFlag::Control => "control".to_string(),
            ScopeFlag::Clipboard => "clipboard".to_string(),
        })
        .collect()
}

/// Parse the requested scope names into flags. Unknown names are refused;
/// `clipboard` parses but is never granted until rd15.
pub fn parse_scope_names(names: &[String]) -> Result<ScopeFlags, DaemonError> {
    let mut flags = Vec::new();
    for name in names {
        match name.as_str() {
            "view" => flags.push(ScopeFlag::View),
            "control" => flags.push(ScopeFlag::Control),
            "clipboard" => flags.push(ScopeFlag::Clipboard),
            other => {
                return Err(DaemonError::Argument(format!(
                    "unknown scope name: {other}"
                )));
            }
        }
    }
    Ok(ScopeFlags::from_flags(flags))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhydesk_directory::ScopeFlag;

    #[test]
    fn no_answer_denies_the_session() {
        // The 30 s timeout rule: no answer is a denial, checked without
        // sleeping (AGENTS.md: injected clock, never sleep in tests).
        let decision = resolve_consent(None);
        assert!(decision.is_denied());
        assert!(decision.scope.is_empty());
        assert_eq!(decision.granted, Vec::<String>::new());
        assert_eq!(
            decision.reason.as_deref(),
            Some("no answer within 30 s"),
            "the reason names the {CONSENT_TIMEOUT_SECS} s window"
        );
    }

    #[test]
    fn view_only_grants_view_and_never_control() {
        let decision = resolve_consent(Some(ConsentAnswer::ViewOnly));
        assert!(!decision.is_denied());
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(!decision.scope.has(ScopeFlag::Control));
        assert_eq!(decision.granted, vec!["view".to_string()]);
        assert_eq!(decision.reason, None);
    }

    #[test]
    fn allow_control_grants_view_and_control() {
        let decision = resolve_consent(Some(ConsentAnswer::AllowControl));
        assert!(decision.scope.has(ScopeFlag::View));
        assert!(decision.scope.has(ScopeFlag::Control));
        assert_eq!(
            decision.granted,
            vec!["view".to_string(), "control".to_string()]
        );
    }

    #[test]
    fn denial_keeps_the_reason_and_no_scope() {
        let decision = resolve_consent(Some(ConsentAnswer::Denied {
            reason: "not approved".to_string(),
        }));
        assert!(decision.is_denied());
        assert_eq!(decision.reason.as_deref(), Some("not approved"));
    }

    #[test]
    fn scope_names_round_trip_through_parsing() {
        let flags = ScopeFlags::from_flags([ScopeFlag::View, ScopeFlag::Control]);
        let names = scope_names(flags);
        assert_eq!(names, vec!["view".to_string(), "control".to_string()]);
        let parsed = parse_scope_names(&names).unwrap();
        assert_eq!(parsed, flags);
    }

    #[test]
    fn unknown_scope_names_are_refused() {
        let error = parse_scope_names(&["view".to_string(), "teleport".to_string()]);
        assert!(matches!(error, Err(DaemonError::Argument(_))));
    }

    #[test]
    fn clipboard_parses_but_is_never_granted_by_the_decision() {
        let parsed = parse_scope_names(&["clipboard".to_string()]).unwrap();
        assert!(parsed.has(ScopeFlag::Clipboard));
        for answer in [ConsentAnswer::ViewOnly, ConsentAnswer::AllowControl] {
            let decision = resolve_consent(Some(answer));
            assert!(!decision.scope.has(ScopeFlag::Clipboard));
        }
    }
}
