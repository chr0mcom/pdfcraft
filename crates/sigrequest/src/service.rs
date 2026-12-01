//! The flows PdfCraft's interface and its automation tools share: send a request and remember it,
//! refresh what is remembered.

use crate::protocol::{Description, MAX_STATUS_IDS, StatusEntry, SubmitRequest};
use crate::registry::now;
use crate::{Error, Provider, Record, Registry};

/// A token for one user action: unique enough to tell two actions apart, not a secret.
pub fn new_token() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("pc-{nanos:x}-{:x}-{:x}", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Sends `pdf` as a request through `provider` and adds it to `registry`.
///
/// When the provider created the request but it could not be written to the list, the error says
/// so and names the id: the request exists and is not to be sent again.
pub fn submit_and_record(
    provider: &Provider,
    description: &Description,
    registry: &Registry,
    request: &SubmitRequest,
    pdf: &[u8],
    document: &str,
) -> Result<Record, Error> {
    let submitted = provider.submit(description, request, pdf)?;
    let mut signers = submitted.signers.clone();
    if signers.is_empty() {
        signers = request
            .signers
            .iter()
            .map(|s| crate::SignerStatus { name: s.name.clone(), email: s.email.clone(), state: crate::SignerState::Waiting, order: s.order })
            .collect();
    }
    let record = Record {
        id: submitted.id.clone(),
        provider: description.name.clone(),
        title: request.title.clone(),
        document: document.to_owned(),
        created: now(),
        state: submitted.state,
        signers,
        checked: Some(now()),
        updated_at: None,
        open_url: submitted.open_url,
        error: None,
        fields: request.fields.clone(),
    };
    registry.add(record.clone()).map_err(|e| {
        Error::Io(format!(
            "the request was created (id {}) but could not be added to the list of requests, so it will not show there: {e}",
            record.id
        ))
    })?;
    Ok(record)
}

/// Asks the provider for the state of every unfinished request of it in `registry` and writes
/// what it said back. Returns every request of this provider; a request the provider could not
/// answer for keeps its last state and carries the reason in `error`.
pub fn refresh(provider: &Provider, description: &Description, registry: &Registry) -> Result<Vec<Record>, Error> {
    let records = registry.load()?;
    let open: Vec<String> = records.iter().filter(|r| r.provider == description.name && !r.state.is_final()).map(|r| r.id.clone()).collect();
    for batch in open.chunks(MAX_STATUS_IDS) {
        let entries = provider.status(batch)?;
        // Reload: the answer can take a while and the list is the one thing this process shares.
        let mut records = registry.load()?;
        for entry in entries {
            let Some(record) = records.iter_mut().find(|r| r.id == entry.id() && r.provider == description.name) else { continue };
            match entry {
                StatusEntry::Status(status) => {
                    record.state = status.state;
                    if !status.signers.is_empty() {
                        record.signers = status.signers;
                    }
                    record.updated_at = status.updated_at.or(record.updated_at.take());
                    record.open_url = status.open_url.or(record.open_url.take());
                    if !status.fields.is_empty() {
                        record.fields = status.fields;
                    }
                    record.checked = Some(now());
                    record.error = None;
                }
                StatusEntry::Failed { error, .. } => {
                    record.checked = Some(now());
                    record.error = Some(error.message);
                }
            }
        }
        registry.save(&records)?;
    }
    Ok(registry.load()?.into_iter().filter(|r| r.provider == description.name).collect())
}
