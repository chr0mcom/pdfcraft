//! Requesting signatures from other people for an open document, through a provider program the
//! user configured (`pdfcraft-sigrequest`). The engine's part is the document: what is sent is
//! the document as Save would write it, edits included, and a document a signing service could not
//! read is refused up front with the reason.

use std::sync::Arc;

use crate::{DocId, Session};

pub use pdfcraft_sigrequest as provider;

/// A document ready to be sent for signature.
#[derive(Clone, Debug)]
pub struct DocumentToSend {
    /// The document's name, as its tab shows it.
    pub name: String,
    /// A proposed title for the request: the name without `.pdf`.
    pub title: String,
    /// The bytes Save would write now.
    pub bytes: Arc<Vec<u8>>,
}

/// The request title proposed for a document named `name`.
pub fn default_title(name: &str) -> String {
    let trimmed = name.trim();
    let stem = trimmed
        .len()
        .checked_sub(4)
        .filter(|&at| trimmed.is_char_boundary(at) && trimmed[at..].eq_ignore_ascii_case(".pdf"))
        .map_or(trimmed, |at| &trimmed[..at]);
    let title: String = stem.chars().filter(|c| !c.is_control()).take(provider::MAX_TITLE_CHARS).collect();
    if title.trim().is_empty() { "Document".to_owned() } else { title }
}

impl Session {
    /// The document `id` as it would go to a provider. Refused, with a reason fit for the user,
    /// when it is not open or is protected by a password (a signing service can't read those).
    pub fn signature_request_document(&self, id: DocId) -> Result<DocumentToSend, String> {
        let doc = self.get(id).ok_or("There is no such document.")?;
        if doc.security_summary().is_some() {
            return Err("This document is protected. Remove its password protection first: a signing service can't read a protected file.".into());
        }
        let bytes = self.save_bytes(id).map_err(|e| format!("The document could not be prepared for sending: {e}"))?;
        Ok(DocumentToSend { name: doc.name.clone(), title: default_title(&doc.name), bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proposed_title_is_the_name_without_its_extension() {
        assert_eq!(default_title("Lease agreement.PDF"), "Lease agreement");
        assert_eq!(default_title("notes"), "notes");
        assert_eq!(default_title(".pdf"), "Document");
        assert_eq!(default_title("ü.pdf"), "ü");
    }

    #[test]
    fn an_open_document_goes_out_as_a_pdf_and_a_missing_one_is_refused() {
        let mut session = Session::new();
        let bytes = session.create_from_text("Agreement", "Sign here").unwrap();
        let id = session.open_new("agreement.pdf", bytes).unwrap();
        let doc = session.signature_request_document(id).unwrap();
        assert!(doc.bytes.starts_with(b"%PDF-"));
        assert_eq!(doc.title, "agreement");
        assert!(session.signature_request_document(DocId(999)).is_err());
    }

    #[test]
    fn a_protected_document_is_refused_with_the_reason() {
        let mut session = Session::new();
        let bytes = session.create_from_text("Secret", "text").unwrap();
        let id = session.open_new("secret.pdf", bytes).unwrap();
        let protection = crate::Protection { open_password: Some("open".into()), permissions_password: Some("owner".into()), ..Default::default() };
        session.apply(id, crate::Edit::Protect(protection)).unwrap();
        assert!(session.get(id).unwrap().security_summary().is_some(), "the protection is pending");
        let reason = session.signature_request_document(id).unwrap_err();
        assert!(reason.contains("protected"), "{reason}");
    }
}
