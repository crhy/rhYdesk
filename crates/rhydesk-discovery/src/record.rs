use std::fmt;
use std::net::{IpAddr, SocketAddr};

use rand_core::{OsRng, RngCore};
use thiserror::Error;

use crate::token::Token;

/// The mDNS service type every rhYdesk announcement uses. Seven characters,
/// within the 15-character service-name limit (RFC 6763 section 7.2).
pub const SERVICE_TYPE: &str = "_rhydesk._udp.local.";

/// The TXT format version this build writes and accepts.
pub const TXT_VERSION: u8 = 1;

/// The maximum number of pair tokens in one announcement. Six tokens keep the
/// TXT record well under the 255-byte per-property limit.
pub const MAX_PAIR_TOKENS: usize = 6;

/// The maximum total size of the announcement TXT, in bytes.
pub const MAX_TXT_BYTES: usize = 250;

/// Where a discovered host came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Source {
    /// Seen over mDNS multicast.
    Multicast,
    /// Supplied explicitly by the user because multicast is blocked.
    Explicit,
}

/// Errors on announcement records and on parsing untrusted discovered records.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum RecordError {
    #[error("record has {0} pair tokens, over the {MAX_PAIR_TOKENS} limit")]
    TooManyPairTokens(usize),
    #[error("record TXT is {0} bytes, over the {MAX_TXT_BYTES}-byte limit")]
    TxtTooLong(usize),
    #[error("record instance name is {0} bytes, over the 63-byte limit")]
    InstanceNameTooLong(usize),
    #[error("record TXT value is not valid UTF-8")]
    InvalidTxt,
    #[error("record TXT version is {0}, this build writes {TXT_VERSION}")]
    UnsupportedVersion(String),
    #[error("record TXT value for key {0} is malformed")]
    MalformedValue(String),
}

/// What a host announces while its share window is open and while it is
/// paired (design section 04).
///
/// The record carries only rotating opaque tokens, a port and addresses. It
/// has no field for a name, a public key or a device ID: those cannot be
/// expressed here, so they can never reach the wire. The instance name and
/// the hostname are fresh random hex from the OS random source, never derived
/// from the machine's identity.
#[derive(Clone, Debug)]
pub struct Record {
    instance_name: String,
    hostname: String,
    invitation: Option<Token>,
    pair_tokens: Vec<Token>,
    port: u16,
    addresses: Vec<IpAddr>,
}

impl Record {
    /// A record with a fresh random opaque instance name and hostname for
    /// `port`; no tokens yet. Addresses stay empty when the bus should fill
    /// them from the host.
    pub fn new(port: u16) -> Result<Self, RecordError> {
        let instance_name = random_hex(8);
        let hostname = format!("{}.local.", random_hex(8));
        let record = Self {
            instance_name,
            hostname,
            invitation: None,
            pair_tokens: Vec::new(),
            port,
            addresses: Vec::new(),
        };
        record.validate()?;
        Ok(record)
    }

    /// Advertise the rotating opaque invitation identifier while the share
    /// window is open.
    pub fn with_invitation(mut self, token: Token) -> Self {
        self.invitation = Some(token);
        self
    }

    /// Advertise the rotating pair-specific tokens of the paired peers.
    pub fn with_pair_tokens(mut self, tokens: Vec<Token>) -> Self {
        self.pair_tokens = tokens;
        self
    }

    /// The addresses to announce; empty means the bus fills them from the host.
    pub fn with_addresses(mut self, addresses: Vec<IpAddr>) -> Self {
        self.addresses = addresses;
        self
    }

    /// Rotate the tokens of this announcement in place, keeping the same
    /// instance name, hostname, port and addresses: the same service instance
    /// re-advertised with fresh tokens (design section 04 rotation).
    pub fn rotate_tokens(
        &mut self,
        invitation: Option<Token>,
        pair_tokens: Vec<Token>,
    ) -> Result<(), RecordError> {
        self.invitation = invitation;
        self.pair_tokens = pair_tokens;
        self.validate()
    }

    /// The random opaque instance name.
    pub fn instance_name(&self) -> &str {
        &self.instance_name
    }

    /// The random opaque hostname, always ending in `.local.`.
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// The rotating invitation identifier, when a share window is open.
    pub fn invitation(&self) -> Option<&Token> {
        self.invitation.as_ref()
    }

    /// The rotating pair-specific tokens.
    pub fn pair_tokens(&self) -> &[Token] {
        &self.pair_tokens
    }

    /// The announced TCP port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The addresses to announce.
    pub fn addresses(&self) -> &[IpAddr] {
        &self.addresses
    }

    /// The TXT properties in wire order: `v`, then `iv`, then `pt`.
    pub fn txt(&self) -> Vec<(String, String)> {
        let mut properties = vec![("v".to_string(), TXT_VERSION.to_string())];
        if let Some(token) = &self.invitation {
            properties.push(("iv".to_string(), token.to_hex()));
        }
        if !self.pair_tokens.is_empty() {
            let joined: Vec<String> = self.pair_tokens.iter().map(Token::to_hex).collect();
            properties.push(("pt".to_string(), joined.join(",")));
        }
        properties
    }

    pub(crate) fn validate(&self) -> Result<(), RecordError> {
        if self.pair_tokens.len() > MAX_PAIR_TOKENS {
            return Err(RecordError::TooManyPairTokens(self.pair_tokens.len()));
        }
        let instance_bytes = self.instance_name.len();
        if instance_bytes > 63 {
            return Err(RecordError::InstanceNameTooLong(instance_bytes));
        }
        let txt_bytes: usize = self
            .txt()
            .iter()
            .map(|(key, value)| key.len() + 1 + value.len())
            .sum();
        if txt_bytes > MAX_TXT_BYTES {
            return Err(RecordError::TxtTooLong(txt_bytes));
        }
        Ok(())
    }
}

/// What a browser learned about one host.
#[derive(Clone, Debug)]
pub struct Discovered {
    /// The random opaque instance name.
    pub instance_name: String,
    /// The addresses the host announced, with the announced port.
    pub addresses: Vec<SocketAddr>,
    /// The rotating invitation identifier, when the TXT carried one.
    pub invitation: Option<Token>,
    /// The rotating pair-specific tokens, when the TXT carried any.
    pub pair_tokens: Vec<Token>,
    /// Whether this came from multicast or from an explicit fallback.
    pub source: Source,
}

/// The parsed TXT of a discovered record: tokens only, never identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedTxt {
    /// The rotating invitation identifier, when present.
    pub invitation: Option<Token>,
    /// The rotating pair-specific tokens, when present.
    pub pair_tokens: Vec<Token>,
}

/// Parse an untrusted discovered TXT with explicit limits: the version must
/// match, every known key must be well-formed hex of the right length, the
/// token count is bounded, and anything malformed rejects the whole record.
/// Unknown keys are ignored.
pub fn parse_txt(properties: &[(String, Option<String>)]) -> Result<ParsedTxt, RecordError> {
    let mut version = None;
    let mut invitation = None;
    let mut pair_tokens: Vec<Token> = Vec::new();
    for (key, value) in properties {
        let value = value.as_deref();
        match key.as_str() {
            "v" => {
                let text = utf8(value)?;
                version = Some(text);
            }
            "iv" => {
                let text = utf8(value)?;
                invitation = Some(
                    Token::from_hex(text).ok_or(RecordError::MalformedValue("iv".to_string()))?,
                );
            }
            "pt" => {
                let text = utf8(value)?;
                if text.is_empty() {
                    return Err(RecordError::MalformedValue("pt".to_string()));
                }
                for entry in text.split(',') {
                    if pair_tokens.len() >= MAX_PAIR_TOKENS {
                        return Err(RecordError::TooManyPairTokens(pair_tokens.len() + 1));
                    }
                    pair_tokens.push(
                        Token::from_hex(entry)
                            .ok_or(RecordError::MalformedValue("pt".to_string()))?,
                    );
                }
            }
            _ => {}
        }
    }
    match version {
        None => return Err(RecordError::UnsupportedVersion("missing".to_string())),
        Some(text) if text != TXT_VERSION.to_string() => {
            return Err(RecordError::UnsupportedVersion(text.to_string()));
        }
        Some(_) => {}
    }
    Ok(ParsedTxt {
        invitation,
        pair_tokens,
    })
}

fn utf8(value: Option<&str>) -> Result<&str, RecordError> {
    value.ok_or(RecordError::InvalidTxt)
}

/// Build the discovered view of a record on the in-process bus.
pub(crate) fn discovered_from_record(record: &Record) -> Discovered {
    let addresses = record
        .addresses()
        .iter()
        .map(|addr| SocketAddr::from((*addr, record.port())))
        .collect();
    Discovered {
        instance_name: record.instance_name().to_string(),
        addresses,
        invitation: record.invitation().copied(),
        pair_tokens: record.pair_tokens().to_vec(),
        source: Source::Multicast,
    }
}

/// Fresh random lowercase hex of `bytes` random bytes; never identity-derived.
fn random_hex(bytes: usize) -> String {
    let mut raw = vec![0u8; bytes];
    OsRng.fill_bytes(&mut raw);
    let mut out = String::with_capacity(bytes * 2);
    for byte in &raw {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

const HEX: &[u8; 16] = b"0123456789abcdef";

impl fmt::Display for Discovered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let addresses: Vec<String> = self.addresses.iter().map(SocketAddr::to_string).collect();
        write!(f, "{}", addresses.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::TOKEN_LEN;

    #[test]
    fn record_carries_only_tokens_and_addresses() {
        let token = Token::from_bytes([0xab; TOKEN_LEN]);
        let record = Record::new(21000)
            .unwrap()
            .with_invitation(token)
            .with_pair_tokens(vec![token])
            .with_addresses(vec![IpAddr::from([127, 0, 0, 1])]);
        assert_eq!(record.invitation(), Some(&token));
        assert_eq!(record.pair_tokens(), &[token]);
        assert_eq!(record.port(), 21000);
        assert_eq!(record.addresses(), &[IpAddr::from([127, 0, 0, 1])]);
        assert!(record.hostname().ends_with(".local."));
    }

    #[test]
    fn txt_round_trips_through_the_parser() {
        let token = Token::from_bytes([0xcd; TOKEN_LEN]);
        let record = Record::new(21000)
            .unwrap()
            .with_invitation(token)
            .with_pair_tokens(vec![token, Token::from_bytes([0xef; TOKEN_LEN])]);
        let properties: Vec<(String, Option<String>)> = record
            .txt()
            .into_iter()
            .map(|(key, value)| (key, Some(value)))
            .collect();
        let parsed = parse_txt(&properties).unwrap();
        assert_eq!(parsed.invitation, Some(token));
        assert_eq!(parsed.pair_tokens.len(), 2);
    }

    #[test]
    fn parse_txt_rejects_bad_version_and_malformed_values() {
        let good = Token::from_bytes([0x11; TOKEN_LEN]).to_hex();
        let cases: Vec<Vec<(String, Option<String>)>> = vec![
            vec![],
            vec![("v".into(), Some("2".into()))],
            vec![
                ("v".into(), Some("1".into())),
                ("iv".into(), Some("zz".into())),
            ],
            vec![
                ("v".into(), Some("1".into())),
                ("pt".into(), Some(String::new())),
            ],
            vec![
                ("v".into(), Some("1".into())),
                (
                    "pt".into(),
                    Some(format!("{good},{good},{good},{good},{good},{good},{good}")),
                ),
            ],
        ];
        for case in cases {
            assert!(parse_txt(&case).is_err(), "{case:?}");
        }
        let unknown_key_ignored = vec![
            ("v".into(), Some("1".into())),
            ("name".into(), Some("Studio PC".into())),
        ];
        let parsed = parse_txt(&unknown_key_ignored).unwrap();
        assert_eq!(parsed.invitation, None);
        assert!(parsed.pair_tokens.is_empty());
    }

    #[test]
    fn too_many_pair_tokens_is_rejected_at_build() {
        let tokens: Vec<Token> = (0..=MAX_PAIR_TOKENS)
            .map(|index| Token::from_bytes([u8::try_from(index).unwrap(); TOKEN_LEN]))
            .collect();
        let record = Record::new(21000).unwrap().with_pair_tokens(tokens);
        assert!(record.validate().is_err());
    }
}
