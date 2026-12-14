//! The authenticated messages exchanged inside the Noise session, after the
//! handshake proved both identities.

use serde::{Deserialize, Serialize};

/// The client's in-session message. A `pair` message carries the display name
/// shown in the host prompt and the possession proof of the invitation
/// secret, sealed over the handshake hash; a `receipt` message carries
/// neither (the device is already approved and only re-fetches its grant).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionMessage {
    pub r#type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<String>,
}

/// The host's decision. `approved` carries the granted scope names;
/// `receipt` carries the stored grant's scope names for a receipt recovery;
/// `denied` carries the reason.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionOutcome {
    pub r#type: String,
    pub scope: Vec<String>,
    pub reason: Option<String>,
}

impl SessionOutcome {
    /// An approved outcome with the granted scope names.
    pub fn approved(scope: &[String]) -> Self {
        Self {
            r#type: "approved".to_string(),
            scope: scope.to_vec(),
            reason: None,
        }
    }

    /// A receipt recovery outcome with the stored grant's scope names.
    pub fn receipt(scope: &[String]) -> Self {
        Self {
            r#type: "receipt".to_string(),
            scope: scope.to_vec(),
            reason: None,
        }
    }

    /// A denied outcome with the reason.
    pub fn denied(reason: &str) -> Self {
        Self {
            r#type: "denied".to_string(),
            scope: Vec::new(),
            reason: Some(reason.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_round_trip_through_json() {
        let approved = SessionOutcome::approved(&["view".to_string(), "control".to_string()]);
        let json = serde_json::to_vec(&approved).unwrap();
        let parsed: SessionOutcome = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed.r#type, "approved");
        assert_eq!(parsed.scope, vec!["view", "control"]);
        assert_eq!(parsed.reason, None);

        let receipt = SessionOutcome::receipt(&["view".to_string()]);
        let json = serde_json::to_vec(&receipt).unwrap();
        let parsed: SessionOutcome = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed.r#type, "receipt");
        assert_eq!(parsed.scope, vec!["view"]);

        let denied = SessionOutcome::denied("access revoked");
        let json = serde_json::to_vec(&denied).unwrap();
        let parsed: SessionOutcome = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed.r#type, "denied");
        assert_eq!(parsed.reason.as_deref(), Some("access revoked"));
    }

    #[test]
    fn session_messages_round_trip_with_and_without_optional_fields() {
        let pair = SessionMessage {
            r#type: "pair".to_string(),
            name: Some("Laptop".to_string()),
            proof: Some("ab".repeat(32)),
        };
        let json = serde_json::to_vec(&pair).unwrap();
        let parsed: SessionMessage = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed.name.as_deref(), Some("Laptop"));
        assert_eq!(parsed.proof.as_deref(), Some("ab".repeat(32).as_str()));

        // The receipt message carries no name and no proof.
        let receipt = SessionMessage {
            r#type: "receipt".to_string(),
            name: None,
            proof: None,
        };
        let json = serde_json::to_vec(&receipt).unwrap();
        let parsed: SessionMessage = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed.r#type, "receipt");
        assert!(parsed.name.is_none());
        assert!(parsed.proof.is_none());
    }
}
