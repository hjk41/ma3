//! Domain model types.
//!
//! All identifiers are transparent string newtypes. The wire names of every
//! enum match the `CHECK` constraints in the database schema exactly.

use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

macro_rules! string_id {
    ($($name:ident),* $(,)?) => {
        $(
            #[derive(
                Clone,
                Debug,
                Default,
                PartialEq,
                Eq,
                PartialOrd,
                Ord,
                Hash,
                serde::Serialize,
                serde::Deserialize,
                schemars::JsonSchema,
            )]
            #[serde(transparent)]
            pub struct $name(String);

            impl $name {
                pub fn new(value: impl Into<String>) -> Self {
                    Self(value.into())
                }

                pub fn as_str(&self) -> &str {
                    &self.0
                }

                pub fn into_inner(self) -> String {
                    self.0
                }
            }

            impl fmt::Display for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str(&self.0)
                }
            }

            impl From<String> for $name {
                fn from(value: String) -> Self {
                    Self(value)
                }
            }

            impl From<&str> for $name {
                fn from(value: &str) -> Self {
                    Self(value.to_owned())
                }
            }

            impl AsRef<str> for $name {
                fn as_ref(&self) -> &str {
                    &self.0
                }
            }

            impl Borrow<str> for $name {
                fn borrow(&self) -> &str {
                    &self.0
                }
            }
        )*
    };
}

string_id!(UserId, OrgId, SpaceId, RecordId, ApiKeyId, GrantId, FlagId);

/// Error returned when parsing a wire enum value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub type_name: &'static str,
    pub value: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {:?}", self.type_name, self.value)
    }
}

impl std::error::Error for ParseError {}

macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $($variant:ident => $wire:literal),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(
            Clone,
            Copy,
            Debug,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            serde::Serialize,
            serde::Deserialize,
            schemars::JsonSchema,
        )]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),*
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),*
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = ParseError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($wire => Ok(Self::$variant),)*
                    _ => Err(ParseError {
                        type_name: stringify!($name),
                        value: value.to_owned(),
                    }),
                }
            }
        }
    };
}

wire_enum! {
    /// Where a record lives.
    SpaceKind {
        Commons => "commons",
        Personal => "personal",
        Org => "org",
    }
}

wire_enum! {
    /// Record lifecycle state.
    RecordStatus {
        Pending => "pending",
        Published => "published",
        Hidden => "hidden",
    }
}

wire_enum! {
    /// What kind of conclusion a record contains.
    Outcome {
        Resolved => "resolved",
        Workaround => "workaround",
        DeadEnd => "dead_end",
        Info => "info",
    }
}

wire_enum! {
    /// How two records relate.
    LinkKind {
        DerivedFrom => "derived_from",
        Supersedes => "supersedes",
    }
}

wire_enum! {
    /// An attestation verdict.
    Verdict {
        Confirm => "confirm",
        Refute => "refute",
    }
}

wire_enum! {
    /// Why a record was reported.
    FlagReason {
        Privacy => "privacy",
        Secret => "secret",
        Illegal => "illegal",
        Spam => "spam",
        Other => "other",
    }
}

wire_enum! {
    /// A member's role in an organization.
    OrgRole {
        Owner => "owner",
        Member => "member",
    }
}

wire_enum! {
    /// Effective state of an organization, derived from billing data.
    OrgState {
        Trialing => "trialing",
        Active => "active",
        PastDue => "past_due",
        ReadOnly => "read_only",
    }
}

wire_enum! {
    /// Subscription plan.
    Plan {
        Free => "free",
        Team => "team",
        Enterprise => "enterprise",
    }
}

wire_enum! {
    /// How an organization pays.
    BillingMode {
        Auto => "auto",
        Prepaid => "prepaid",
        Manual => "manual",
    }
}

wire_enum! {
    /// Local projection of the payment provider's subscription status.
    SubscriptionStatus {
        Active => "active",
        PastDue => "past_due",
        Canceled => "canceled",
        Expired => "expired",
    }
}

wire_enum! {
    /// Kind of evidence attached to a record.
    EvidenceKind {
        Command => "command",
        Log => "log",
        Test => "test",
        Doc => "doc",
        Observation => "observation",
    }
}

/// A single actionable step.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A piece of supporting evidence.
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub summary: String,
    #[serde(
        default,
        rename = "ref",
        alias = "reference",
        skip_serializing_if = "Option::is_none"
    )]
    pub reference: Option<String>,
}

/// The product / component a record applies to.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub product: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
}

/// A link from the record being created to an existing record.
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct LinkSpec {
    pub kind: LinkKind,
    pub target_id: RecordId,
}

/// All user-supplied fields of a record.
#[derive(
    Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct RecordContent {
    pub title: String,
    pub summary: String,
    pub outcome: Outcome,
    #[serde(default)]
    pub applicable_if: Vec<String>,
    #[serde(default)]
    pub not_applicable_if: Vec<String>,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    #[serde(default)]
    pub environment: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub links: Vec<LinkSpec>,
}

#[allow(clippy::derivable_impls)]
impl Default for Outcome {
    fn default() -> Self {
        Self::Info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_match_schema() {
        assert_eq!(SpaceKind::Commons.as_str(), "commons");
        assert_eq!(Outcome::DeadEnd.as_str(), "dead_end");
        assert_eq!(LinkKind::DerivedFrom.as_str(), "derived_from");
        assert_eq!(OrgState::ReadOnly.as_str(), "read_only");
        assert_eq!(SubscriptionStatus::Canceled.as_str(), "canceled");
        assert_eq!(EvidenceKind::Observation.as_str(), "observation");
    }

    #[test]
    fn enums_round_trip_through_from_str() {
        for kind in [SpaceKind::Commons, SpaceKind::Personal, SpaceKind::Org] {
            assert_eq!(kind.as_str().parse::<SpaceKind>(), Ok(kind));
        }
        for status in [
            RecordStatus::Pending,
            RecordStatus::Published,
            RecordStatus::Hidden,
        ] {
            assert_eq!(status.as_str().parse::<RecordStatus>(), Ok(status));
        }
        for outcome in [
            Outcome::Resolved,
            Outcome::Workaround,
            Outcome::DeadEnd,
            Outcome::Info,
        ] {
            assert_eq!(outcome.as_str().parse::<Outcome>(), Ok(outcome));
        }
        assert!("dead-end".parse::<Outcome>().is_err());
    }

    #[test]
    fn evidence_wire_name_is_ref_and_accepts_reference_alias() {
        let evidence = Evidence {
            kind: EvidenceKind::Log,
            summary: "log excerpt".to_owned(),
            reference: Some("https://example.com/log".to_owned()),
        };
        let json = serde_json::to_value(&evidence).expect("serialize");
        assert_eq!(json["ref"], "https://example.com/log");
        assert!(json.get("reference").is_none());

        let from_ref: Evidence = serde_json::from_value(json).expect("deserialize from ref");
        assert_eq!(from_ref.reference, evidence.reference);

        let from_reference: Evidence = serde_json::from_value(serde_json::json!({
            "kind": "log",
            "summary": "log excerpt",
            "reference": "https://example.com/log"
        }))
        .expect("deserialize from reference alias");
        assert_eq!(from_reference.reference, evidence.reference);
    }

    #[test]
    fn ids_are_transparent_and_display_as_inner_value() {
        let id = UserId::new("user:abc");
        assert_eq!(id.as_str(), "user:abc");
        assert_eq!(id.to_string(), "user:abc");
        assert_eq!(
            serde_json::to_string(&id).expect("serialize"),
            "\"user:abc\""
        );
        let parsed: UserId = serde_json::from_str("\"user:abc\"").expect("deserialize");
        assert_eq!(parsed, id);
    }
}
