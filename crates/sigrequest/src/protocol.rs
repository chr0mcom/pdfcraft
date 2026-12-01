//! The wire types of provider protocol version 1 (`docs/signature-request-providers.md`), and the
//! checks the host makes on what it sends and on what comes back.
//!
//! Both directions are validated: a request the host would send is refused here with a named
//! reason, and a response that breaks the protocol is an error, never a guess.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;

/// The protocol version this host speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// The longest request title, in characters.
pub const MAX_TITLE_CHARS: usize = 200;
/// The longest signer name, in characters.
pub const MAX_NAME_CHARS: usize = 200;
/// The longest email address, in characters.
pub const MAX_EMAIL_CHARS: usize = 254;
/// The most signers one request has.
pub const MAX_SIGNERS: usize = 50;
/// The most ids one `status` call asks for.
pub const MAX_STATUS_IDS: usize = 100;
/// The longest request id a provider may return, in characters.
pub const MAX_ID_CHARS: usize = 256;
/// The most signature fields one request carries.
pub const MAX_FIELDS: usize = 200;
/// The field type every provider that places fields knows: a mark where a signer's signature appears.
pub const FIELD_SIGNATURE: &str = "signature";

/// One person asked to sign.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signer {
    pub name: String,
    pub email: String,
    /// Signing order from 1; signers with the same number sign in parallel. `None`: no order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
}

/// Where a request stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    /// Created; nobody has been asked yet.
    Draft,
    /// Waiting for the signers.
    Pending,
    PartiallySigned,
    /// Complete: the signed PDF can be fetched.
    Signed,
    /// Declined, expired or otherwise ended without all signatures.
    Failed,
    Cancelled,
    /// A state this host does not know (a newer provider): shown as such, never as progress.
    #[default]
    #[serde(other)]
    Unknown,
}

impl RequestState {
    /// The English name shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            RequestState::Draft => "Draft",
            RequestState::Pending => "Waiting for signatures",
            RequestState::PartiallySigned => "Partly signed",
            RequestState::Signed => "Signed",
            RequestState::Failed => "Failed",
            RequestState::Cancelled => "Cancelled",
            RequestState::Unknown => "Unknown",
        }
    }

    /// Whether nothing more will happen to the request: it needs no refresh.
    pub fn is_final(self) -> bool {
        matches!(self, RequestState::Signed | RequestState::Failed | RequestState::Cancelled)
    }

    /// The name used in JSON.
    pub fn name(self) -> &'static str {
        match self {
            RequestState::Draft => "draft",
            RequestState::Pending => "pending",
            RequestState::PartiallySigned => "partially_signed",
            RequestState::Signed => "signed",
            RequestState::Failed => "failed",
            RequestState::Cancelled => "cancelled",
            RequestState::Unknown => "unknown",
        }
    }
}

/// Where one signer stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignerState {
    Waiting,
    Signed,
    Declined,
    #[default]
    #[serde(other)]
    Unknown,
}

impl SignerState {
    /// The English name shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            SignerState::Waiting => "Waiting",
            SignerState::Signed => "Signed",
            SignerState::Declined => "Declined",
            SignerState::Unknown => "Unknown",
        }
    }
}

/// A signer and what they have done.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignerStatus {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub state: SignerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
}

/// What a provider can do (`describe`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    pub cancel: bool,
    pub signing_order: bool,
    pub draft: bool,
    /// The field types the provider can place; none means it takes no fields at all.
    pub field_types: Vec<String>,
    /// Whether the provider can place fields on pages whose `/Rotate` is not 0.
    pub rotated_page_fields: bool,
}

impl Capabilities {
    /// Whether the provider places `kind` fields.
    pub fn places(&self, kind: &str) -> bool {
        self.field_types.iter().any(|t| t == kind)
    }
}

/// A rectangle on a page in the protocol's frame: PDF points on the page as a viewer shows it
/// (after `/Rotate`), measured from the bottom-left corner of the visible page area with `y` up.
/// `x` and `y` are the lower-left corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A mark where one signer signs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    /// 0-based index into the request's signers.
    pub signer: usize,
    /// One of the provider's `field_types`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The page, counted from 1.
    pub page: u32,
    pub rect: FieldRect,
    /// The page's `/Rotate` (0, 90, 180 or 270); the `rect` is already in the visible frame.
    #[serde(default)]
    pub page_rotation: u16,
}

impl Field {
    /// A signature field.
    pub fn signature(signer: usize, page: u32, rect: FieldRect, page_rotation: u16) -> Field {
        Field { signer, kind: FIELD_SIGNATURE.to_owned(), page, rect, page_rotation }
    }
}

/// Reads `fields` of a status answer entry by entry: one a newer provider shapes differently is
/// left out instead of failing the whole answer.
fn lenient_fields<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Field>, D::Error> {
    let raw = Vec::<Value>::deserialize(deserializer).unwrap_or_default();
    Ok(raw.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

/// A provider's answer to `describe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    pub protocol: u32,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub capabilities: Capabilities,
}

impl Description {
    /// The label to show for the provider.
    pub fn label(&self) -> &str {
        self.display_name.as_deref().filter(|n| !n.trim().is_empty()).unwrap_or(&self.name)
    }
}

/// What the user asks for: a request for the document handed over with it.
#[derive(Clone, Debug, PartialEq)]
pub struct SubmitRequest {
    /// One token per user action, repeated when that action is retried (8 to 128 of `A-Za-z0-9_-`).
    pub client_token: String,
    pub title: String,
    /// `true` invites the signers now; `false` creates a draft.
    pub send: bool,
    pub signers: Vec<Signer>,
    /// Where each signer signs, in the protocol's frame; empty for none.
    pub fields: Vec<Field>,
}

/// A provider's answer to `submit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Submitted {
    pub id: String,
    pub state: RequestState,
    #[serde(default)]
    pub signers: Vec<SignerStatus>,
    #[serde(default)]
    pub open_url: Option<String>,
}

/// One request as `status` reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestStatus {
    pub id: String,
    pub state: RequestState,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub signers: Vec<SignerStatus>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub open_url: Option<String>,
    /// The fields as the provider holds them, when it says.
    #[serde(default, deserialize_with = "lenient_fields")]
    pub fields: Vec<Field>,
}

/// What a provider says when it refuses or fails; also the error object of the protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderError {
    /// One of the protocol's codes; an unknown code is kept as sent.
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

/// The answer for one id of a `status` call.
#[derive(Clone, Debug, PartialEq)]
pub enum StatusEntry {
    Status(RequestStatus),
    Failed { id: String, error: ProviderError },
}

impl StatusEntry {
    pub fn id(&self) -> &str {
        match self {
            StatusEntry::Status(s) => &s.id,
            StatusEntry::Failed { id, .. } => id,
        }
    }
}

/// Whether `text` has no control characters and is not blank.
fn plain(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

/// A plausible email address: one `@`, text either side, a dot in the domain, no spaces. The
/// provider and the service decide what is deliverable; this only keeps obvious slips out.
pub fn plausible_email(email: &str) -> bool {
    if email.chars().count() > MAX_EMAIL_CHARS || email.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';')) {
        return false;
    }
    let mut parts = email.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(local), Some(domain), None) => {
            !local.is_empty() && !domain.starts_with('.') && !domain.ends_with('.') && domain.contains('.') && !domain.contains("..")
        }
        _ => false,
    }
}

/// Whether `token` has the form `client_token` needs.
pub fn valid_token(token: &str) -> bool {
    (8..=128).contains(&token.len()) && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl SubmitRequest {
    /// Refuses a request the protocol forbids, naming the first problem in words for the user.
    pub fn validate(&self) -> Result<(), Error> {
        let bad = |m: String| Err(Error::InvalidRequest(m));
        if !valid_token(&self.client_token) {
            return bad("the request token must be 8 to 128 letters, digits, - or _".into());
        }
        if !plain(&self.title) || self.title.chars().count() > MAX_TITLE_CHARS {
            return bad(format!("the title must be 1 to {MAX_TITLE_CHARS} characters without control characters"));
        }
        if self.signers.is_empty() {
            return bad("name at least one signer".into());
        }
        if self.signers.len() > MAX_SIGNERS {
            return bad(format!("a request takes at most {MAX_SIGNERS} signers"));
        }
        for (i, signer) in self.signers.iter().enumerate() {
            let n = i + 1;
            if !plain(&signer.name) || signer.name.chars().count() > MAX_NAME_CHARS {
                return bad(format!("signer {n}: the name must be 1 to {MAX_NAME_CHARS} characters"));
            }
            if !plausible_email(&signer.email) {
                return bad(format!("signer {n}: “{}” is not an email address", signer.email));
            }
            if signer.order == Some(0) {
                return bad(format!("signer {n}: the signing order starts at 1"));
            }
        }
        let ordered = self.signers.iter().filter(|s| s.order.is_some()).count();
        if ordered != 0 && ordered != self.signers.len() {
            return bad("give every signer a signing order or none".into());
        }
        let mut seen = std::collections::HashSet::new();
        for signer in &self.signers {
            if !seen.insert(signer.email.to_ascii_lowercase()) {
                return Err(Error::InvalidRequest(format!("{} is listed twice", signer.email)));
            }
        }
        self.validate_fields()
    }

    fn validate_fields(&self) -> Result<(), Error> {
        let bad = |m: String| Err(Error::InvalidRequest(m));
        if self.fields.len() > MAX_FIELDS {
            return bad(format!("a request takes at most {MAX_FIELDS} signature fields"));
        }
        for (i, f) in self.fields.iter().enumerate() {
            let n = i + 1;
            if f.signer >= self.signers.len() {
                return bad(format!(
                    "field {n}: signer {} does not exist (the request has {} signers, counted from 0)",
                    f.signer,
                    self.signers.len()
                ));
            }
            if f.kind.trim().is_empty() || f.kind.chars().any(char::is_control) {
                return bad(format!("field {n}: the type is missing"));
            }
            if f.page == 0 {
                return bad(format!("field {n}: pages are counted from 1"));
            }
            let r = f.rect;
            if ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) || r.x < 0.0 || r.y < 0.0 || r.width <= 0.0 || r.height <= 0.0 {
                return bad(format!("field {n}: the rectangle needs finite numbers, x and y from 0 and a positive width and height"));
            }
            if !matches!(f.page_rotation, 0 | 90 | 180 | 270) {
                return bad(format!("field {n}: the page rotation is 0, 90, 180 or 270"));
            }
        }
        Ok(())
    }

    /// Refuses what `description`'s provider did not say it can do: fields at all, a field type it does
    /// not place, fields on a rotated page. Checked before anything is sent: the provider is never given
    /// what it did not advertise, and nothing is dropped silently.
    pub fn check_against(&self, description: &Description) -> Result<(), Error> {
        let caps = &description.capabilities;
        for (i, f) in self.fields.iter().enumerate() {
            let n = i + 1;
            if !caps.places(&f.kind) {
                return Err(Error::InvalidRequest(format!(
                    "field {n}: {} can't place “{}” fields{}",
                    description.label(),
                    f.kind,
                    if caps.field_types.is_empty() {
                        " (it takes no fields at all)".to_owned()
                    } else {
                        format!(" (it places: {})", caps.field_types.join(", "))
                    }
                )));
            }
            if f.page_rotation != 0 && !caps.rotated_page_fields {
                return Err(Error::InvalidRequest(format!(
                    "field {n}: page {} is rotated, and {} can't place fields on rotated pages",
                    f.page,
                    description.label()
                )));
            }
        }
        if self.signers.iter().any(|s| s.order.is_some()) && !caps.signing_order {
            return Err(Error::InvalidRequest(format!("{} does not support a signing order", description.label())));
        }
        if !self.send && !caps.draft {
            return Err(Error::InvalidRequest(format!("{} can't create drafts", description.label())));
        }
        Ok(())
    }
}

/// Checks a request id a provider returned.
pub(crate) fn check_id(id: &str) -> Result<(), Error> {
    if id.is_empty() || id.chars().count() > MAX_ID_CHARS || id.chars().any(char::is_control) {
        return Err(Error::Protocol("the provider returned an unusable request id".into()));
    }
    Ok(())
}

/// Reads `value` as `T`, naming the operation when the shape is wrong.
pub(crate) fn parse<T: serde::de::DeserializeOwned>(operation: &str, value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|e| Error::Protocol(format!("the provider's {operation} answer is malformed: {e}")))
}

/// Reads the `requests` array of a `status` answer: one entry per asked id, in order.
pub(crate) fn parse_status(ids: &[String], value: Value) -> Result<Vec<StatusEntry>, Error> {
    let entries = value
        .get("requests")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Protocol("the provider's status answer has no `requests` list".into()))?;
    if entries.len() != ids.len() {
        return Err(Error::Protocol(format!("the provider answered {} requests for {} asked", entries.len(), ids.len())));
    }
    let mut out = Vec::with_capacity(entries.len());
    for (entry, asked) in entries.iter().zip(ids) {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
        if id != asked {
            return Err(Error::Protocol("the provider answered the requests in another order or with other ids".into()));
        }
        if let Some(error) = entry.get("error") {
            out.push(StatusEntry::Failed { id: id.to_owned(), error: parse("status", error.clone())? });
        } else {
            let status: RequestStatus = parse("status", entry.clone())?;
            out.push(StatusEntry::Status(status));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> SubmitRequest {
        SubmitRequest {
            client_token: "token-0001".into(),
            title: "Agreement".into(),
            send: false,
            signers: vec![Signer { name: "Ada".into(), email: "ada@example.org".into(), order: None }],
            fields: Vec::new(),
        }
    }

    #[test]
    fn a_complete_request_is_accepted_and_each_slip_is_named() {
        assert!(request().validate().is_ok());
        type Slip = fn(&mut SubmitRequest);
        let slips: [(&str, Slip); 8] = [
            ("token", |r| r.client_token = "x".into()),
            ("title", |r| r.title = "  ".into()),
            ("signer", |r| r.signers.clear()),
            ("not an email", |r| r.signers[0].email = "ada@".into()),
            ("name", |r| r.signers[0].name = "A\nB".into()),
            ("order", |r| r.signers[0].order = Some(0)),
            ("every signer", |r| {
                r.signers.push(Signer { name: "Bo".into(), email: "bo@example.org".into(), order: None });
                r.signers[0].order = Some(1);
            }),
            ("twice", |r| r.signers.push(Signer { name: "Again".into(), email: "ADA@example.org".into(), order: None })),
        ];
        for (needle, change) in slips {
            let mut r = request();
            change(&mut r);
            let message = r.validate().expect_err(needle).to_string();
            assert!(message.contains(needle), "{needle}: {message}");
        }
    }

    #[test]
    fn an_unknown_state_is_kept_apart_from_every_known_one() {
        let s: RequestStatus = serde_json::from_value(serde_json::json!({ "id": "1", "state": "teleported" })).unwrap();
        assert_eq!(s.state, RequestState::Unknown);
        assert!(!s.state.is_final(), "an unknown state is not treated as an end");
    }

    #[test]
    fn a_status_answer_must_match_the_ids_asked() {
        let ids = vec!["a".to_owned(), "b".to_owned()];
        let ok = serde_json::json!({ "requests": [
            { "id": "a", "state": "signed" },
            { "id": "b", "error": { "code": "not_found", "message": "gone" } },
        ]});
        let entries = parse_status(&ids, ok).unwrap();
        assert!(matches!(&entries[1], StatusEntry::Failed { error, .. } if error.code == "not_found"));
        for wrong in [
            serde_json::json!({ "requests": [{ "id": "a", "state": "signed" }] }),
            serde_json::json!({ "requests": [{ "id": "b", "state": "signed" }, { "id": "a", "state": "signed" }] }),
            serde_json::json!({ "nothing": [] }),
        ] {
            assert!(matches!(parse_status(&ids, wrong), Err(Error::Protocol(_))));
        }
    }
}
