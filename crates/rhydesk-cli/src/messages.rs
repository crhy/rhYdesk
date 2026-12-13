//! The authenticated messages exchanged inside the Noise session, after the
//! handshake proved both identities.

use serde::{Deserialize, Serialize};

/// The client's pair request: the display name shown in the host prompt.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionMessage {
    pub r#type: String,
    pub name: String,
}

/// The host's decision. `approved` carries the granted scope names;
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

        let denied = SessionOutcome::denied("access revoked");
        let json = serde_json::to_vec(&denied).unwrap();
        let parsed: SessionOutcome = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed.r#type, "denied");
        assert_eq!(parsed.reason.as_deref(), Some("access revoked"));
    }
}
