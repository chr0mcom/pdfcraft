//! Everything that can go wrong between PdfCraft and a provider, each named for the user.

use crate::protocol::ProviderError;

/// A failed provider operation. None of these is ever shown as success.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// No provider program is set.
    #[error("No signature-request provider is set. Choose its program in Preferences.")]
    NotConfigured,
    /// The set program is not usable: not absolute, missing, not a file or not executable.
    #[error("The signature-request provider can't be used: {0}")]
    BadProgram(String),
    /// What the user asked for breaks the protocol's limits.
    #[error("The request can't be sent: {0}")]
    InvalidRequest(String),
    /// The program could not be started.
    #[error("The provider program could not start: {0}")]
    Spawn(String),
    /// The program ran past its time limit and was stopped.
    #[error("The provider did not answer within {0} seconds and was stopped.")]
    Timeout(u64),
    /// The program wrote more than the limit and was stopped.
    #[error("The provider wrote more than {0} bytes and was stopped.")]
    OutputTooLarge(u64),
    /// The program failed without a protocol error object (a crash, or output that isn't JSON).
    #[error("The provider failed{}{}", .code.map(|c| format!(" (exit code {c})")).unwrap_or_default(), if .stderr.is_empty() { String::new() } else { format!(": {}", .stderr) })]
    Failed { code: Option<i32>, stderr: String },
    /// The program answered, but not as the protocol says.
    #[error("The provider's answer breaks the protocol: {0}")]
    Protocol(String),
    /// The provider reported an error of its own.
    #[error("{}", .0.message)]
    Provider(ProviderError),
    /// A local file or folder could not be read or written.
    #[error("A file problem stopped the request: {0}")]
    Io(String),
}

impl Error {
    /// The protocol's error code, when the provider sent one.
    pub fn provider_code(&self) -> Option<&str> {
        match self {
            Error::Provider(e) => Some(&e.code),
            _ => None,
        }
    }

    /// Whether repeating the same call later may help, by the provider's word or because it was a time-out.
    pub fn retryable(&self) -> bool {
        match self {
            Error::Provider(e) => e.retryable,
            Error::Timeout(_) => true,
            _ => false,
        }
    }
}
