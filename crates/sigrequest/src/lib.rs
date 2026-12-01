//! pdfcraft-sigrequest: signature requests through a provider the user configured.
//!
//! - **Layer:** L4. No PDF, no UI, no network code and no knowledge of any signing service.
//! - [`Provider`] runs the program the user chose, one process per operation, and speaks the
//!   JSON-over-stdio protocol of `docs/signature-request-providers.md`: `describe`, `submit`,
//!   `status`, `fetch` and `cancel`. Nothing runs until one of them is called; with no program
//!   configured ([`configured_program`]) the feature is off.
//! - [`Registry`] is the local list of the requests this user sent, kept in a JSON file.
//! - The process runner is compiled out for wasm32, like the Tesseract integration.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod error;
#[cfg(not(target_arch = "wasm32"))]
mod process;
#[cfg(target_arch = "wasm32")]
mod process_stub;
mod protocol;
mod provider;
mod registry;
mod service;

pub use error::Error;
pub use protocol::{
    Capabilities, Description, FIELD_SIGNATURE, Field, FieldRect, MAX_EMAIL_CHARS, MAX_FIELDS, MAX_NAME_CHARS, MAX_SIGNERS, MAX_TITLE_CHARS,
    PROTOCOL_VERSION, ProviderError, RequestState, RequestStatus, Signer, SignerState, SignerStatus, StatusEntry, SubmitRequest, Submitted,
    plausible_email, valid_token,
};
pub use provider::{MAX_DOCUMENT_BYTES, PROVIDER_ENV, Provider, configured_program};
pub use registry::{MAX_RECORDS, REGISTRY_ENV, Record, Registry, default_registry_path, registry_env_path};
pub use service::{new_token, refresh, submit_and_record};
