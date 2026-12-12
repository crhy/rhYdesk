/// One client a revoke would affect, named for the "Are you sure?" dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedClient {
    /// The client's name at approval time.
    pub name: String,
    /// The short fingerprint of the client's device ID.
    pub fingerprint: String,
}

/// Exactly what a revoke will change, so the app can show it before asking.
///
/// The design (docs/DESIGN.md, "Instant revoke and new QR"): each revoke asks
/// "Are you sure?" first, naming exactly what changes ("Road laptop will be
/// disconnected and can no longer connect"). Cancel changes nothing; the plan
/// is only produced, the state only changes when [`crate::Access::revoke`] or
/// [`crate::Access::revoke_all`] runs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RevokePlan {
    /// The clients that would be affected, in grant order.
    pub affected: Vec<PlannedClient>,
}

impl RevokePlan {
    /// Whether no client would be affected.
    pub fn is_empty(&self) -> bool {
        self.affected.is_empty()
    }

    /// A sentence naming exactly what changes, for the confirmation dialog.
    pub fn describe(&self) -> String {
        match self.affected.len() {
            0 => "No approved clients will be affected.".to_string(),
            1 => format!(
                "{} will be disconnected and can no longer connect.",
                self.affected[0].name
            ),
            count => format!(
                "{count} clients will be disconnected and can no longer connect: {}.",
                self.affected
                    .iter()
                    .map(|client| client.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(name: &str) -> PlannedClient {
        PlannedClient {
            name: name.to_string(),
            fingerprint: "ABCD-EFGH-IJKL-MNOP".to_string(),
        }
    }

    #[test]
    fn plan_describes_no_change_when_empty() {
        let plan = RevokePlan::default();
        assert!(plan.is_empty());
        assert_eq!(plan.describe(), "No approved clients will be affected.");
    }

    #[test]
    fn plan_names_the_affected_client() {
        let plan = RevokePlan {
            affected: vec![client("Road laptop")],
        };
        assert_eq!(
            plan.describe(),
            "Road laptop will be disconnected and can no longer connect."
        );
    }

    #[test]
    fn plan_lists_every_client_when_several_are_affected() {
        let plan = RevokePlan {
            affected: vec![client("Road laptop"), client("Studio PC")],
        };
        assert_eq!(
            plan.describe(),
            "2 clients will be disconnected and can no longer connect: Road laptop, Studio PC."
        );
    }
}
