//! The provider client: the five operations of the protocol over an external program.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Error;
#[cfg(not(target_arch = "wasm32"))]
use crate::process::{Operation, TempDir};
#[cfg(target_arch = "wasm32")]
use crate::process_stub::{Operation, TempDir};
use crate::protocol::{
    Description, MAX_STATUS_IDS, PROTOCOL_VERSION, RequestState, StatusEntry, SubmitRequest, Submitted, check_id, parse, parse_status,
};

/// The environment variable that names the provider program when no setting does (the setting
/// of the command line and automation tools, which have no preferences).
pub const PROVIDER_ENV: &str = "PDFCRAFT_SIGNATURE_PROVIDER";

/// The largest signed document accepted from a provider.
pub const MAX_DOCUMENT_BYTES: u64 = 512 * 1024 * 1024;

/// The program the user configured, from their setting (an empty one counts as none) or else
/// from [`PROVIDER_ENV`]. `None` means the feature is off.
pub fn configured_program(setting: Option<&str>) -> Option<PathBuf> {
    let setting = setting.map(str::trim).filter(|s| !s.is_empty());
    match setting {
        Some(path) => Some(PathBuf::from(path)),
        None => std::env::var_os(PROVIDER_ENV).filter(|v| !v.is_empty()).map(PathBuf::from),
    }
}

/// A signature-request provider: an executable the user chose.
#[derive(Clone, Debug)]
pub struct Provider {
    program: PathBuf,
    /// A shorter limit than the protocol's, when set.
    timeout: Option<std::time::Duration>,
}

impl Provider {
    /// The provider at `program`, which must be an absolute path to an executable file.
    pub fn new(program: PathBuf) -> Result<Provider, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        crate::process::program_is_usable(&program).map_err(Error::BadProgram)?;
        Ok(Provider { program, timeout: None })
    }

    /// The provider named by the setting or the environment; [`Error::NotConfigured`] when neither names one.
    pub fn configured(setting: Option<&str>) -> Result<Provider, Error> {
        Provider::new(configured_program(setting).ok_or(Error::NotConfigured)?)
    }

    /// The same provider with every run limited to `timeout` (never longer than the protocol allows).
    pub fn with_timeout(mut self, timeout: std::time::Duration) -> Provider {
        self.timeout = Some(timeout);
        self
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn call(&self, operation: Operation, request: Value) -> Result<Value, Error> {
        crate::process::run(&self.program, operation, &request, self.timeout.map(|t| t.min(operation.timeout())))
    }

    #[cfg(target_arch = "wasm32")]
    fn call(&self, _: Operation, _: Value) -> Result<Value, Error> {
        // Nothing may spawn on the web: the program and the time limit stay unused.
        let _ = (&self.program, self.timeout);
        Err(Error::Spawn("signature-request providers are not available on the web".into()))
    }

    /// Asks the provider who it is and what it can do. Works offline.
    pub fn describe(&self) -> Result<Description, Error> {
        let answer = self.call(Operation::Describe, json!({ "protocol": PROTOCOL_VERSION }))?;
        let description: Description = parse("describe", answer)?;
        if description.protocol != PROTOCOL_VERSION {
            return Err(Error::Protocol(format!("the provider speaks protocol {}, PdfCraft speaks {PROTOCOL_VERSION}", description.protocol)));
        }
        if description.name.trim().is_empty() {
            return Err(Error::Protocol("the provider did not name itself".into()));
        }
        Ok(description)
    }

    /// Creates a request for the PDF `pdf`. The document goes to the provider in a private
    /// temporary file that is removed afterwards. `description` is what the provider said about
    /// itself: a request that asks for more than it advertised (fields, a field type, a rotated
    /// page, an order, a draft) is refused here, before a process starts.
    pub fn submit(&self, description: &Description, request: &SubmitRequest, pdf: &[u8]) -> Result<Submitted, Error> {
        request.validate()?;
        request.check_against(description)?;
        if !pdf.starts_with(b"%PDF-") {
            return Err(Error::InvalidRequest("the document is not a PDF".into()));
        }
        let dir = TempDir::create()?;
        let path = dir.path().join("document.pdf");
        write_private(&path, pdf)?;
        let mut body = json!({
            "protocol": PROTOCOL_VERSION,
            "client_token": request.client_token,
            "title": request.title,
            "document_path": path.to_string_lossy(),
            "send": request.send,
            "signers": request.signers,
        });
        // Fields go only when there are some: a provider that predates them never sees the member.
        if !request.fields.is_empty() {
            body["fields"] = json!(request.fields);
        }
        let submitted: Submitted = parse("submit", self.call(Operation::Submit, body)?)?;
        check_id(&submitted.id)?;
        // A provider that invited nobody must not say so, and a draft is never "pending".
        let honest = if request.send {
            matches!(submitted.state, RequestState::Pending | RequestState::PartiallySigned | RequestState::Signed)
        } else {
            submitted.state == RequestState::Draft
        };
        if !honest {
            return Err(Error::Protocol(format!(
                "asked to {}, the provider answered “{}”",
                if request.send { "invite the signers" } else { "create a draft" },
                submitted.state.name()
            )));
        }
        Ok(submitted)
    }

    /// The state of each of `ids` (1 to 100), one entry per id in the same order.
    pub fn status(&self, ids: &[String]) -> Result<Vec<StatusEntry>, Error> {
        if ids.is_empty() || ids.len() > MAX_STATUS_IDS {
            return Err(Error::InvalidRequest(format!("ask for 1 to {MAX_STATUS_IDS} requests at a time")));
        }
        ids.iter().try_for_each(|id| check_id(id).map_err(|_| Error::InvalidRequest("a request id is not usable".into())))?;
        let answer = self.call(Operation::Status, json!({ "protocol": PROTOCOL_VERSION, "ids": ids }))?;
        parse_status(ids, answer)
    }

    /// The signed PDF of a completed request. The provider writes it into a private temporary
    /// folder; what comes back is checked to be a regular file that starts like a PDF.
    pub fn fetch(&self, id: &str) -> Result<Vec<u8>, Error> {
        check_id(id).map_err(|_| Error::InvalidRequest("the request id is not usable".into()))?;
        let dir = TempDir::create()?;
        let destination = dir.path().join("signed.pdf");
        let answer =
            self.call(Operation::Fetch, json!({ "protocol": PROTOCOL_VERSION, "id": id, "destination_path": destination.to_string_lossy() }))?;
        drop(answer);
        read_signed(&destination)
    }

    /// Withdraws a request. Needs the provider's `cancel` capability.
    pub fn cancel(&self, id: &str) -> Result<RequestState, Error> {
        check_id(id).map_err(|_| Error::InvalidRequest("the request id is not usable".into()))?;
        let answer = self.call(Operation::Cancel, json!({ "protocol": PROTOCOL_VERSION, "id": id }))?;
        let state: RequestState = parse("cancel", answer.get("state").cloned().unwrap_or(Value::Null))?;
        if state != RequestState::Cancelled {
            return Err(Error::Protocol(format!("asked to cancel, the provider answered “{}”", state.name())));
        }
        Ok(state)
    }
}

/// Writes `bytes` to a new file only the user can read (owner-only on Unix).
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| Error::Io(format!("writing the document for the provider failed: {e}")))?;
    file.write_all(bytes).map_err(|e| Error::Io(format!("writing the document for the provider failed: {e}")))
}

/// Reads what a provider left at `path` after `fetch`, refusing anything but a regular PDF file.
fn read_signed(path: &Path) -> Result<Vec<u8>, Error> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| Error::Protocol("the provider reported success but wrote no file".into()))?;
    if !meta.is_file() {
        return Err(Error::Protocol("the provider's result is not a regular file".into()));
    }
    if meta.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::Protocol("the signed document is larger than PdfCraft accepts".into()));
    }
    let bytes = std::fs::read(path).map_err(|e| Error::Io(format!("reading the signed document failed: {e}")))?;
    if !bytes.starts_with(b"%PDF-") {
        return Err(Error::Protocol("the provider's result is not a PDF".into()));
    }
    Ok(bytes)
}
