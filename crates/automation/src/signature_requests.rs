//! Signature-request tools: send the open document to other people for signature through the
//! provider program the user configured, follow the requests, withdraw one and fetch the signed
//! copy. The program is never an argument: it is the user's setting (`PDFCRAFT_SIGNATURE_PROVIDER`),
//! so a tool call can't pick what runs. With none set, every tool says so and starts nothing.

use pdfcraft_engine::signature_requests::complete_fields;
use pdfcraft_engine::signature_requests::provider::{
    self, Description, Field, FieldRect, Provider, Record, Registry, RequestState, Signer, SubmitRequest, new_token, refresh, submit_and_record,
};
use serde_json::{Value, json};

use crate::{Args, Automation, Result, ToolError, failed};

fn bad(m: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(m.into())
}

/// The JSON a record is reported as.
fn record_json(r: &Record) -> Value {
    json!({
        "id": r.id,
        "title": r.title,
        "document": r.document,
        "state": r.state.name(),
        "state_label": r.state.label(),
        "created": r.created,
        "checked": r.checked,
        "updated_at": r.updated_at,
        "open_url": r.open_url,
        "error": r.error,
        "fields": r.fields.iter().map(field_json).collect::<Vec<_>>(),
        "signers": r.signers.iter().map(|s| json!({ "name": s.name, "email": s.email, "state": s.state.label().to_ascii_lowercase(), "order": s.order })).collect::<Vec<_>>(),
    })
}

fn field_json(f: &Field) -> Value {
    json!({
        "signer": f.signer, "type": f.kind, "page": f.page, "page_rotation": f.page_rotation,
        "rect": { "x": f.rect.x, "y": f.rect.y, "width": f.rect.width, "height": f.rect.height },
    })
}

/// The `fields` argument: the protocol's shape (signer index, type, page, rect in the visible-page frame).
fn fields_arg(a: &Args) -> Result<Vec<Field>> {
    let Some(list) = a.get("fields").filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let list = list.as_array().ok_or_else(|| bad("fields must be a list"))?;
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            let n = i + 1;
            let signer = v
                .get("signer")
                .and_then(Value::as_u64)
                .and_then(|s| usize::try_from(s).ok())
                .ok_or_else(|| bad(format!("fields[{n}].signer must be a whole number: the signer's index, counted from 0")))?;
            let kind = match v.get("type") {
                None | Some(Value::Null) => provider::FIELD_SIGNATURE,
                Some(t) => t.as_str().ok_or_else(|| bad(format!("fields[{n}].type must be text")))?,
            };
            let page = v
                .get("page")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok())
                .filter(|p| *p >= 1)
                .ok_or_else(|| bad(format!("fields[{n}].page must be a whole number from 1")))?;
            let rect = v.get("rect").ok_or_else(|| bad(format!("fields[{n}].rect is missing")))?;
            let num = |k: &str| rect.get(k).and_then(Value::as_f64).ok_or_else(|| bad(format!("fields[{n}].rect.{k} must be a number")));
            let rotation = match v.get("page_rotation") {
                None | Some(Value::Null) => 0,
                Some(r) => r
                    .as_u64()
                    .and_then(|r| u16::try_from(r).ok())
                    .filter(|r| matches!(r, 0 | 90 | 180 | 270))
                    .ok_or_else(|| bad(format!("fields[{n}].page_rotation must be 0, 90, 180 or 270")))?,
            };
            Ok(Field {
                signer,
                kind: kind.to_owned(),
                page,
                rect: FieldRect { x: num("x")?, y: num("y")?, width: num("width")?, height: num("height")? },
                page_rotation: rotation,
            })
        })
        .collect()
}

fn signers_arg(a: &Args) -> Result<Vec<Signer>> {
    let list = a.get("signers").and_then(Value::as_array).ok_or_else(|| Args::missing("signers"))?;
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            let n = i + 1;
            let name = v.get("name").and_then(Value::as_str).ok_or_else(|| bad(format!("signers[{n}].name must be text")))?;
            let email = v.get("email").and_then(Value::as_str).ok_or_else(|| bad(format!("signers[{n}].email must be text")))?;
            let order = match v.get("order") {
                None | Some(Value::Null) => None,
                Some(o) => Some(
                    o.as_u64()
                        .and_then(|o| u32::try_from(o).ok())
                        .filter(|o| *o >= 1)
                        .ok_or_else(|| bad(format!("signers[{n}].order must be a whole number from 1")))?,
                ),
            };
            Ok(Signer { name: name.trim().to_owned(), email: email.trim().to_owned(), order })
        })
        .collect()
}

impl Automation {
    /// The configured provider and what it says about itself (it is asked, once).
    fn signature_provider(&self) -> Result<(Provider, Description)> {
        let provider = Provider::configured(self.signature_provider.as_deref()).map_err(failed)?;
        let description = provider.describe().map_err(failed)?;
        Ok((provider, description))
    }

    fn signature_registry(&self) -> Result<Registry> {
        match &self.signature_registry {
            Some(path) => Ok(Registry::new(path.clone())),
            None => Registry::default_location().map_err(failed),
        }
    }

    /// `sign_request_provider`: whether a provider is set, and what it is.
    pub(crate) fn sign_request_provider(&self) -> Result<Value> {
        let Some(program) = provider::configured_program(self.signature_provider.as_deref()) else {
            return Ok(
                json!({ "configured": false, "note": "No provider is set: set PDFCRAFT_SIGNATURE_PROVIDER to the absolute path of a signature-request provider program." }),
            );
        };
        let program_text = program.to_string_lossy().into_owned();
        let provider = match Provider::new(program) {
            Ok(p) => p,
            Err(e) => return Ok(json!({ "configured": true, "program": program_text, "usable": false, "error": e.to_string() })),
        };
        match provider.describe() {
            Ok(d) => Ok(json!({
                "configured": true,
                "program": program_text,
                "usable": true,
                "name": d.name,
                "version": d.version,
                "display_name": d.label(),
                "capabilities": {
                    "cancel": d.capabilities.cancel,
                    "signing_order": d.capabilities.signing_order,
                    "draft": d.capabilities.draft,
                    "field_types": d.capabilities.field_types,
                    "rotated_page_fields": d.capabilities.rotated_page_fields,
                },
            })),
            Err(e) => Ok(json!({ "configured": true, "program": program_text, "usable": false, "error": e.to_string() })),
        }
    }

    /// `sign_request_submit`: send the open document to the signers, or save it as a draft.
    pub(crate) fn sign_request_submit(&mut self, a: &Args) -> Result<Value> {
        let id = self.doc(a)?.id;
        let send = a.opt_bool("send")?.ok_or_else(|| Args::missing("send"))?;
        let signers = signers_arg(a)?;
        let document = self.session.signature_request_document(id).map_err(failed)?;
        let title = a.opt_str("title")?.map(str::trim).filter(|t| !t.is_empty()).map_or(document.title.clone(), str::to_owned);
        let mut fields = fields_arg(a)?;
        // The page rotation is the document's to say; each field is also checked to lie on its page.
        complete_fields(&mut fields, &document.pages).map_err(failed)?;
        let request = SubmitRequest { client_token: new_token(), title, send, signers, fields };
        request.validate().map_err(failed)?;
        let (provider, description) = self.signature_provider()?;
        request.check_against(&description).map_err(failed)?;
        let registry = self.signature_registry()?;
        let record = submit_and_record(&provider, &description, &registry, &request, &document.bytes, &document.name).map_err(failed)?;
        Ok(json!({ "provider": description.name, "request": record_json(&record) }))
    }

    /// `sign_request_pages`: the visible area of each page in the frame signature fields use.
    pub(crate) fn sign_request_pages(&mut self, a: &Args) -> Result<Value> {
        let id = self.doc(a)?.id;
        let document = self.session.signature_request_document(id).map_err(failed)?;
        let wanted: Option<Vec<usize>> = if a.get("pages").is_some_and(|v| !v.is_null()) { Some(self.pages(a, "pages")?) } else { None };
        let pages: Vec<Value> = document
            .pages
            .iter()
            .filter(|p| wanted.as_ref().is_none_or(|w| w.contains(&(p.page as usize - 1))))
            .map(|p| json!({ "page": p.page, "width": p.width, "height": p.height, "rotation": p.rotation }))
            .collect();
        Ok(
            json!({ "frame": "points, origin at the bottom-left of the visible page area, y up, as the page is shown (after rotation)", "pages": pages }),
        )
    }

    /// `sign_request_list`: the requests this user sent through the provider, refreshed from it.
    pub(crate) fn sign_request_list(&mut self, a: &Args) -> Result<Value> {
        let refresh_first = a.opt_bool("refresh")?.unwrap_or(true);
        let (provider, description) = self.signature_provider()?;
        let registry = self.signature_registry()?;
        let records = if refresh_first {
            refresh(&provider, &description, &registry).map_err(failed)?
        } else {
            registry.load().map_err(failed)?.into_iter().filter(|r| r.provider == description.name).collect()
        };
        Ok(json!({
            "provider": description.name,
            "refreshed": refresh_first,
            "count": records.len(),
            "requests": records.iter().map(record_json).collect::<Vec<_>>(),
        }))
    }

    /// `sign_request_cancel`: withdraw a request.
    pub(crate) fn sign_request_cancel(&mut self, a: &Args) -> Result<Value> {
        let id = a.str("id")?.to_owned();
        let (provider, description) = self.signature_provider()?;
        if !description.capabilities.cancel {
            return Err(failed("this provider can't cancel requests"));
        }
        let registry = self.signature_registry()?;
        let state = provider.cancel(&id).map_err(failed)?;
        let listed = registry
            .update(&description.name, &id, |r| {
                r.state = state;
                r.error = None;
            })
            .map_err(|e| failed(format!("the request was cancelled, but the list of requests could not be updated: {e}")))?;
        Ok(json!({ "id": id, "state": state.name(), "listed": listed }))
    }

    /// `sign_request_fetch`: write the signed PDF of a completed request to `out`.
    pub(crate) fn sign_request_fetch(&mut self, a: &Args) -> Result<Value> {
        let id = a.str("id")?.to_owned();
        let out = a.str("out")?;
        let target = self.resolve(out, true)?;
        if target.exists() {
            return Err(failed(format!("{out} already exists: choose a new file")));
        }
        let (provider, description) = self.signature_provider()?;
        let bytes = provider.fetch(&id).map_err(failed)?;
        crate::write_atomic(&target, &bytes)?;
        // What was fetched is the end of the request: remember it as signed (the provider said so by handing the file over).
        if let Ok(registry) = self.signature_registry() {
            let _ = registry.update(&description.name, &id, |r| r.state = RequestState::Signed);
        }
        Ok(json!({ "id": id, "path": target.to_string_lossy(), "bytes": bytes.len() }))
    }
}
