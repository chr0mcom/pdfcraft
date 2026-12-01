//! Requesting signatures from other people: the "Request signatures…" dialog (recipients) and the
//! "Signature requests" overview (state, refresh, cancel, open the signed copy).
//!
//! Both talk to the provider program the user configured in Preferences, through
//! `pdfcraft_engine::signature_requests`. Nothing here runs a process until the user opens one of
//! the dialogs, and neither is reachable while no provider is set. The provider is asked on the
//! host's job queue, never on the interface thread. What a provider says is shown as it said it;
//! a request is never reported as sent, cancelled or fetched until the provider answered so.

use std::path::PathBuf;

use craft::behavior::{Selection, keyed};
use craft::host::Wake;
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::dialog::{DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Shade, Spinner, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::Row;
use craft::ui::list::{List, ListRow};
use craft::ui::notices::{Notice, NoticeLayout};
use craft::ui::patterns::form_dialogs::{FormButtons, FormDialog};
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use egui::Ui;
use pdfcraft_engine::signature_requests::{
    DocumentToSend,
    provider::{self, Description, Provider, Record, Registry, RequestState, Signer, SubmitRequest},
};

use crate::PdfCraftApp;

/// The most recipient rows the dialog offers (the protocol's limit).
const MAX_ROWS: usize = provider::MAX_SIGNERS;

/// Where the request list is kept for this app: next to the other per-user data, or in the
/// platform's folder; `None` where files are not kept (the web).
fn registry_path(app: &PdfCraftApp) -> Option<PathBuf> {
    if let Some(path) = app.signature_registry_file.clone().or_else(provider::registry_env_path) {
        return Some(path);
    }
    crate::persist::recovery::default_dictionary_dir().map(|dictionary| dictionary.with_file_name("SignatureRequests").join("requests.json"))
}

/// The English label of a request state, as a catalog key.
fn state_label(state: RequestState) -> String {
    match state {
        RequestState::Draft => tl!("Draft"),
        RequestState::Pending => tl!("Waiting for signatures"),
        RequestState::PartiallySigned => tl!("Partly signed"),
        RequestState::Signed => tl!("Signed"),
        RequestState::Failed => tl!("Failed"),
        RequestState::Cancelled => tl!("Cancelled"),
        RequestState::Unknown => tl!("Unknown"),
    }
    .to_string()
}

fn signer_state_label(state: provider::SignerState) -> String {
    match state {
        provider::SignerState::Waiting => tl!("waiting"),
        provider::SignerState::Signed => tl!("signed"),
        provider::SignerState::Declined => tl!("declined"),
        provider::SignerState::Unknown => tl!("unknown"),
    }
    .to_string()
}

/// What a provider call sent back to a dialog.
enum Reply {
    Described(Result<Description, provider::Error>),
    Sent(Result<Record, provider::Error>),
    Listed { description: Description, records: Vec<Record>, refresh_error: Option<provider::Error> },
    ListFailed(provider::Error),
    Cancelled(Result<String, provider::Error>),
    Fetched(Result<(String, Vec<u8>), provider::Error>),
}

type Jobs = JobQueue<u64, Reply>;

fn queue(app: &PdfCraftApp, name: &'static str) -> (Jobs, Wake) {
    let wake = app.wake.clone();
    (JobQueue::new(app.host.jobs_shared().clone(), wake.clone(), QueueOptions { lanes: 1, name, ..QueueOptions::default() }), wake)
}

// ---- Request signatures ------------------------------------------------------------------

/// One recipient row.
#[derive(Clone, Debug, Default, PartialEq)]
struct RecipientRow {
    name: String,
    email: String,
    order: String,
}

/// What the person typed.
#[derive(Clone, Debug, PartialEq)]
struct Draft {
    title: String,
    rows: Vec<RecipientRow>,
    /// Create a draft that invites nobody, instead of inviting the signers now.
    draft_only: bool,
}

impl Default for Draft {
    fn default() -> Self {
        Draft { title: String::new(), rows: vec![RecipientRow::default()], draft_only: false }
    }
}

impl Draft {
    /// The protocol request this draft makes, or why it can't be sent yet. `ordered`: the
    /// provider honours a signing order, so the order boxes count.
    fn request(&self, token: &str, ordered: bool) -> Result<SubmitRequest, String> {
        let mut signers = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let n = i + 1;
            let order = match row.order.trim() {
                _ if !ordered => None,
                "" => None,
                text => Some(
                    text.parse::<u32>()
                        .ok()
                        .filter(|o| *o >= 1)
                        .ok_or_else(|| crate::i18n::fmt(tl!("Recipient {n}: the order is a whole number from 1."), &[("n", &n.to_string())]))?,
                ),
            };
            signers.push(Signer { name: row.name.trim().to_owned(), email: row.email.trim().to_owned(), order });
        }
        let request = SubmitRequest { client_token: token.to_owned(), title: self.title.trim().to_owned(), send: !self.draft_only, signers, fields: Vec::new() };
        request.validate().map(|()| request).map_err(|e| match e {
            provider::Error::InvalidRequest(message) => message,
            other => other.to_string(),
        })
    }
}

enum RequestPhase {
    /// Asking the provider who it is.
    Checking,
    Ready(Description),
    Sending(Description),
    Sent(Record),
    /// The provider can't be used at all.
    Unavailable(String),
}

/// "Request signatures…" over one document.
pub(crate) struct RequestSignaturesDialog {
    id: DialogId,
    draft: Draft,
    document: DocumentToSend,
    setting: Option<String>,
    registry: Option<PathBuf>,
    queue: Jobs,
    serial: u64,
    phase: RequestPhase,
    /// Why the last attempt failed, shown over the form so the person can fix it or try again.
    problem: Option<String>,
    /// The token of the last attempt and what it asked for: a repeat of the same request keeps its
    /// token, so a provider can tell a retry from a second request.
    attempt: Option<(String, SubmitRequest)>,
    started: bool,
}

impl RequestSignaturesDialog {
    fn description(&self) -> Option<&Description> {
        match &self.phase {
            RequestPhase::Ready(d) | RequestPhase::Sending(d) => Some(d),
            _ => None,
        }
    }

    /// Starts the call that asks the provider who it is.
    fn check(&mut self) {
        self.started = true;
        self.serial += 1;
        let setting = self.setting.clone();
        self.queue
            .submit(self.serial, Priority::VISIBLE, move |_| Reply::Described(Provider::configured(setting.as_deref()).and_then(|p| p.describe())));
    }

    fn take_replies(&mut self) {
        while let Some(finished) = self.queue.try_recv() {
            if finished.key != self.serial {
                continue;
            }
            match (finished.result, std::mem::replace(&mut self.phase, RequestPhase::Checking)) {
                (Reply::Described(Ok(d)), _) => {
                    // A provider without drafts can only invite.
                    if !d.capabilities.draft {
                        self.draft.draft_only = false;
                    }
                    self.phase = RequestPhase::Ready(d);
                }
                (Reply::Described(Err(e)), _) => self.phase = RequestPhase::Unavailable(e.to_string()),
                (Reply::Sent(Ok(record)), _) => self.phase = RequestPhase::Sent(record),
                (Reply::Sent(Err(e)), RequestPhase::Sending(d)) => {
                    self.problem = Some(e.to_string());
                    self.phase = RequestPhase::Ready(d);
                }
                (_, phase) => self.phase = phase,
            }
        }
    }

    /// Sends the request the form describes.
    fn send(&mut self, request: SubmitRequest) {
        let RequestPhase::Ready(description) = std::mem::replace(&mut self.phase, RequestPhase::Checking) else { return };
        self.problem = None;
        self.serial += 1;
        self.attempt = Some((request.client_token.clone(), request.clone()));
        let (setting, registry, document, description_for_job) =
            (self.setting.clone(), self.registry.clone(), self.document.clone(), description.clone());
        self.phase = RequestPhase::Sending(description);
        self.queue.submit(self.serial, Priority::VISIBLE, move |_| {
            let result = (|| {
                let provider = Provider::configured(setting.as_deref())?;
                let registry = Registry::new(registry.ok_or_else(|| provider::Error::Io("this build keeps no list of signature requests".into()))?);
                provider::submit_and_record(&provider, &description_for_job, &registry, &request, &document.bytes, &document.name)
            })();
            Reply::Sent(result)
        });
    }

    /// The token for the request now typed: the last attempt's when it is the same request.
    fn token_for(&self, ordered: bool) -> String {
        if let Some((token, last)) = &self.attempt
            && let Ok(now) = self.draft.request(token, ordered)
            && now == *last
        {
            return token.clone();
        }
        provider::new_token()
    }
}

fn recipient_rows(ui: &mut Ui, draft: &mut Draft, ordered: bool) {
    let mut remove = None;
    let count = draft.rows.len();
    for (i, row) in draft.rows.iter_mut().enumerate() {
        let n = (i + 1).to_string();
        Row::new().show(ui, |ui, _| {
            TextField::new(crate::i18n::fmt(tl!("Name {n}"), &[("n", &n)]), Bind::bound(&mut row.name))
                .placeholder(tl!("Name").to_string())
                .limit(provider::MAX_NAME_CHARS)
                .show(ui);
            TextField::new(crate::i18n::fmt(tl!("Email {n}"), &[("n", &n)]), Bind::bound(&mut row.email))
                .placeholder("name@example.org")
                .limit(provider::MAX_EMAIL_CHARS)
                .show(ui);
            if ordered {
                TextField::new(crate::i18n::fmt(tl!("Order {n}"), &[("n", &n)]), Bind::bound(&mut row.order))
                    .placeholder(tl!("Order").to_string())
                    .limit(3)
                    .show(ui);
            }
            if count > 1 && Button::new(crate::i18n::fmt(tl!("Remove recipient {n}"), &[("n", &n)])).show(ui).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        draft.rows.remove(i);
    }
    if draft.rows.len() < MAX_ROWS && Button::new(tl!("Add recipient").to_string()).show(ui).clicked() {
        draft.rows.push(RecipientRow::default());
    }
}

impl StackDialog for RequestSignaturesDialog {
    type Result = ();

    fn id(&self) -> DialogId {
        self.id
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<()>> {
        if !self.started {
            self.check();
        }
        self.take_replies();
        let ready = matches!(self.phase, RequestPhase::Ready(_));
        let sending = matches!(self.phase, RequestPhase::Sending(_));
        let ordered = self.description().is_some_and(|d| d.capabilities.signing_order);
        let can_draft = self.description().is_some_and(|d| d.capabilities.draft);
        let provider_name = self.description().map(|d| d.label().to_owned()).unwrap_or_default();
        let validity = if ready { self.draft.request("check-token", ordered).map(|_| ()) } else { Ok(()) };
        let ok_label = if self.draft.draft_only { tl!("Create draft") } else { tl!("Send request") };
        let RequestSignaturesDialog { draft, phase, problem, document, .. } = self;
        let mut pressed = false;
        let mut dialog = FormDialog::new(tl!("Request signatures").to_string(), Bind::bound(&mut *draft))
            .enter_confirms(false)
            .accept_stays_open(true)
            .closable(!sending);
        if ready {
            dialog = dialog.ok_label(ok_label.to_string()).ok_enabled(validity.is_ok()).cancel_label(tl!("Cancel").to_string());
            if let Err(reason) = &validity {
                dialog = dialog.ok_reason(reason.clone());
            }
        } else {
            dialog = dialog.buttons(FormButtons::Close).cancel_label(tl!("Close").to_string());
            if sending {
                dialog = dialog.extra_buttons([FooterButton::new(tl!("Sending…").to_string(), DialogRole::Other).enabled(false)]);
            }
        }
        let out = dialog.show(ui, |ui, _, d| match phase {
            RequestPhase::Checking => {
                Row::new().show(ui, |ui, _| {
                    Spinner::new().show(ui);
                    Text::new(tl!("Asking the provider…").to_string()).show(ui);
                });
                false
            }
            RequestPhase::Unavailable(why) => {
                Notice::new(Tone::Bad, why.clone()).layout(NoticeLayout::Inline).show(ui);
                Text::new(tl!("Check the provider program in Preferences ▸ Signature requests.").to_string()).shade(Shade::Muted).show(ui);
                false
            }
            RequestPhase::Sent(record) => {
                let message = if record.state == RequestState::Draft {
                    crate::i18n::fmt(tl!("A draft of “{title}” was created. Nobody has been asked to sign yet."), &[("title", &record.title)])
                } else {
                    crate::i18n::fmt(tl!("“{title}” was sent for signature."), &[("title", &record.title)])
                };
                Notice::new(Tone::Good, message).layout(NoticeLayout::Inline).show(ui);
                Text::new(tl!("Follow it in File ▸ Signature requests.").to_string()).shade(Shade::Muted).show(ui);
                if let Some(url) = &record.open_url {
                    Text::new(url.clone()).shade(Shade::Muted).show(ui);
                }
                false
            }
            RequestPhase::Sending(_) => {
                Row::new().show(ui, |ui, _| {
                    Spinner::new().show(ui);
                    Text::new(tl!("Sending the document to the provider…").to_string()).show(ui);
                });
                false
            }
            RequestPhase::Ready(_) => {
                Text::new(crate::i18n::fmt(tl!("Provider: {name}"), &[("name", &provider_name)])).shade(Shade::Muted).show(ui);
                Text::new(crate::i18n::fmt(tl!("Document: {name}"), &[("name", &document.name)])).shade(Shade::Muted).show(ui);
                if let Some(why) = problem.as_ref() {
                    Notice::new(Tone::Bad, why.clone()).layout(NoticeLayout::Inline).show(ui);
                }
                Field::new(tl!("Title").to_string()).show(ui, |ui, _| {
                    TextField::new(tl!("Title").to_string(), Bind::bound(&mut d.title)).limit(provider::MAX_TITLE_CHARS).show(ui);
                });
                recipient_rows(ui, d, ordered);
                if ordered {
                    Text::new(
                        tl!(
                            "With an order, the person numbered 1 signs first; the same number signs together. Leave every order empty for no order."
                        )
                        .to_string(),
                    )
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                }
                if can_draft {
                    Checkbox::new(Bind::bound(&mut d.draft_only)).label(tl!("Only create a draft: don't invite anyone yet").to_string()).show(ui);
                }
                Text::new(tl!("Signature fields are placed in the provider's own service, not here.").to_string())
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                true
            }
        });
        if out.picked == Some(0) && ready {
            pressed = true;
        }
        if pressed {
            let token = self.token_for(ordered);
            match self.draft.request(&token, ordered) {
                Ok(request) => self.send(request),
                Err(reason) => self.problem = Some(reason),
            }
            return None;
        }
        // While a request is on its way the dialog stays: closing now would hide the answer.
        match out.closed {
            Some(_) if !sending => Some(DialogResult::Cancel),
            _ => None,
        }
    }
}

// ---- Signature requests ------------------------------------------------------------------

enum Overview {
    Checking,
    Ready(Description),
    Unavailable(String),
}

/// What the overview waits for.
#[derive(Clone, Copy, PartialEq)]
enum Busy {
    Refreshing,
    Cancelling,
    Fetching,
}

/// The overview of the requests this user sent.
pub(crate) struct SignatureRequestsDialog {
    id: DialogId,
    setting: Option<String>,
    registry: Option<PathBuf>,
    queue: Jobs,
    serial: u64,
    started: bool,
    state: Overview,
    records: Vec<Record>,
    selected: Option<String>,
    /// What is running now, for the status line.
    busy: Option<Busy>,
    /// The last outcome, shown above the list.
    notice: Option<(Tone, String)>,
    /// The request whose cancel waits for a second press.
    confirming: Option<String>,
    /// A signed copy that arrived, waiting for the app to open it.
    to_open: Option<(String, Vec<u8>)>,
}

impl SignatureRequestsDialog {
    fn selected_record(&self) -> Option<&Record> {
        let id = self.selected.as_deref()?;
        self.records.iter().find(|r| r.id == id)
    }

    /// The signed copy that arrived since the last call: its name and bytes.
    pub(crate) fn take_signed_copy(&mut self) -> Option<(String, Vec<u8>)> {
        self.to_open.take()
    }

    fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.busy = None;
        self.serial
    }

    /// Describes the provider, lists what the registry holds and asks the provider for news.
    fn refresh(&mut self) {
        self.started = true;
        let serial = self.next_serial();
        self.busy = Some(Busy::Refreshing);
        let (setting, registry) = (self.setting.clone(), self.registry.clone());
        self.queue.submit(serial, Priority::VISIBLE, move |_| {
            let work = || -> Result<(Description, Vec<Record>, Option<provider::Error>), provider::Error> {
                let provider = Provider::configured(setting.as_deref())?;
                let description = provider.describe()?;
                let registry = Registry::new(registry.ok_or_else(|| provider::Error::Io("this build keeps no list of signature requests".into()))?);
                match provider::refresh(&provider, &description, &registry) {
                    Ok(records) => Ok((description, records, None)),
                    // The states could not be refreshed: still show what is remembered, and say why.
                    Err(e) => {
                        let records = registry.load()?.into_iter().filter(|r| r.provider == description.name).collect();
                        Ok((description, records, Some(e)))
                    }
                }
            };
            match work() {
                Ok((description, records, refresh_error)) => Reply::Listed { description, records, refresh_error },
                Err(e) => Reply::ListFailed(e),
            }
        });
    }

    fn cancel_request(&mut self, id: String) {
        let serial = self.next_serial();
        self.busy = Some(Busy::Cancelling);
        self.confirming = None;
        let (setting, registry) = (self.setting.clone(), self.registry.clone());
        self.queue.submit(serial, Priority::VISIBLE, move |_| {
            let result = (|| {
                let provider = Provider::configured(setting.as_deref())?;
                let description = provider.describe()?;
                if !description.capabilities.cancel {
                    return Err(provider::Error::Provider(provider::ProviderError {
                        code: "unsupported".into(),
                        message: "This provider can't cancel requests.".into(),
                        retryable: false,
                    }));
                }
                provider.cancel(&id)?;
                // The provider said so; the list follows. A list that can't be written is said, not hidden.
                if let Some(path) = registry {
                    Registry::new(path).update(&description.name, &id, |r| {
                        r.state = RequestState::Cancelled;
                        r.error = None;
                    })?;
                }
                Ok(id)
            })();
            Reply::Cancelled(result)
        });
    }

    fn fetch(&mut self, record: Record) {
        let serial = self.next_serial();
        self.busy = Some(Busy::Fetching);
        let setting = self.setting.clone();
        self.queue.submit(serial, Priority::VISIBLE, move |_| {
            let result = Provider::configured(setting.as_deref()).and_then(|p| p.fetch(&record.id)).map(|bytes| {
                let stem = record.title.trim();
                (format!("{} (signed).pdf", if stem.is_empty() { "Document" } else { stem }), bytes)
            });
            Reply::Fetched(result)
        });
    }

    fn take_replies(&mut self) {
        while let Some(finished) = self.queue.try_recv() {
            if finished.key != self.serial {
                continue;
            }
            self.busy = None;
            match finished.result {
                Reply::Listed { description, records, refresh_error } => {
                    self.state = Overview::Ready(description);
                    self.records = records;
                    self.records.sort_by_key(|r| std::cmp::Reverse(r.created));
                    self.notice = refresh_error
                        .map(|e| (Tone::Warn, crate::i18n::fmt(tl!("The states could not be refreshed: {why}"), &[("why", &e.to_string())])));
                    if self.selected.as_ref().is_none_or(|id| !self.records.iter().any(|r| &r.id == id)) {
                        self.selected = self.records.first().map(|r| r.id.clone());
                    }
                }
                Reply::ListFailed(e) => self.state = Overview::Unavailable(e.to_string()),
                Reply::Cancelled(Ok(id)) => {
                    if let Some(r) = self.records.iter_mut().find(|r| r.id == id) {
                        r.state = RequestState::Cancelled;
                    }
                    self.notice = Some((Tone::Good, tl!("The request was cancelled. Its signers can no longer sign.").to_string()));
                }
                Reply::Cancelled(Err(e)) => {
                    self.notice = Some((Tone::Bad, crate::i18n::fmt(tl!("The request was not cancelled: {why}"), &[("why", &e.to_string())])))
                }
                Reply::Fetched(Ok(copy)) => {
                    self.notice = Some((Tone::Good, tl!("The signed PDF is open.").to_string()));
                    self.to_open = Some(copy);
                }
                Reply::Fetched(Err(e)) => {
                    self.notice = Some((Tone::Bad, crate::i18n::fmt(tl!("The signed PDF could not be fetched: {why}"), &[("why", &e.to_string())])))
                }
                Reply::Described(_) | Reply::Sent(_) => {}
            }
        }
    }
}

/// One request as a list row's two lines: the title, then its state and signers.
fn row_texts(record: &Record) -> (String, String) {
    let signed = record.signers.iter().filter(|s| s.state == provider::SignerState::Signed).count();
    let mut detail = state_label(record.state);
    if !record.signers.is_empty() {
        detail = crate::i18n::fmt(
            tl!("{state} · {signed} of {total} signed"),
            &[("state", &detail), ("signed", &signed.to_string()), ("total", &record.signers.len().to_string())],
        );
    }
    if let Some(why) = &record.error {
        detail = crate::i18n::fmt(tl!("{state} · not refreshed: {why}"), &[("state", &detail), ("why", why)]);
    }
    (record.title.clone(), detail)
}

impl StackDialog for SignatureRequestsDialog {
    type Result = ();

    fn id(&self) -> DialogId {
        self.id
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<()>> {
        if !self.started {
            self.refresh();
        }
        self.take_replies();
        let working = self.busy.is_some();
        let ready = matches!(self.state, Overview::Ready(_));
        let can_cancel_feature = matches!(&self.state, Overview::Ready(d) if d.capabilities.cancel);
        let selected = self.selected_record().cloned();
        let confirming = self.confirming.clone();
        let mut extras = Vec::new();
        if confirming.is_some() {
            extras.push(FooterButton::new(tl!("Cancel this request").to_string(), DialogRole::Other).enabled(!working));
            extras.push(FooterButton::new(tl!("Keep it").to_string(), DialogRole::Other));
        } else if ready {
            extras.push(FooterButton::new(tl!("Refresh").to_string(), DialogRole::Other).enabled(!working));
            let cancellable = selected.as_ref().is_some_and(|r| !r.state.is_final()) && can_cancel_feature;
            extras.push(FooterButton::new(tl!("Cancel request…").to_string(), DialogRole::Other).enabled(cancellable && !working));
            extras.push(
                FooterButton::new(tl!("Open signed PDF").to_string(), DialogRole::Other)
                    .enabled(selected.as_ref().is_some_and(|r| r.state == RequestState::Signed) && !working),
            );
        }
        let mut chosen = None;
        let out = {
            let SignatureRequestsDialog { state, records, selected: selected_id, notice, busy, .. } = self;
            let mut unit = ();
            FormDialog::new(tl!("Signature requests").to_string(), Bind::bound(&mut unit))
                .buttons(FormButtons::Close)
                .cancel_label(tl!("Close").to_string())
                .extra_buttons(extras)
                .show(ui, |ui, _, _| {
                    match state {
                        Overview::Checking => {
                            Row::new().show(ui, |ui, _| {
                                Spinner::new().show(ui);
                                Text::new(tl!("Asking the provider…").to_string()).show(ui);
                            });
                        }
                        Overview::Unavailable(why) => {
                            Notice::new(Tone::Bad, why.clone()).layout(NoticeLayout::Inline).show(ui);
                            Text::new(tl!("Check the provider program in Preferences ▸ Signature requests.").to_string())
                                .shade(Shade::Muted)
                                .show(ui);
                        }
                        Overview::Ready(description) => {
                            Text::new(crate::i18n::fmt(tl!("Provider: {name}"), &[("name", description.label())])).shade(Shade::Muted).show(ui);
                            if let Some((tone, message)) = notice.as_ref() {
                                Notice::new(*tone, message.clone()).layout(NoticeLayout::Inline).show(ui);
                            }
                            if let Some(what) = busy {
                                let message = match what {
                                    Busy::Refreshing => tl!("Asking the provider for the current states…"),
                                    Busy::Cancelling => tl!("Cancelling the request…"),
                                    Busy::Fetching => tl!("Fetching the signed PDF…"),
                                };
                                Row::new().show(ui, |ui, _| {
                                    Spinner::new().show(ui);
                                    Text::new(message.to_string()).show(ui);
                                });
                            }
                            if records.is_empty() {
                                Text::new(tl!("No signature requests were sent from this computer yet.").to_string()).show(ui);
                            } else {
                                let order: Vec<usize> = (0..records.len()).collect();
                                let rows = keyed(&order, |i| *i);
                                let current = selected_id.as_ref().and_then(|id| records.iter().position(|r| &r.id == id));
                                let mut selection = Selection::new(current.into_iter().collect(), current, current);
                                List::new(tl!("Signature requests").to_string())
                                    .natural_height(true)
                                    .select(SelectMode::Single)
                                    .selection(Bind::bound(&mut selection))
                                    .show_items(ui, &rows, &mut |key, item| {
                                        let Some(record) = records.get(*key) else { return ListRow::new(String::new()) };
                                        let (title, detail) = row_texts(record);
                                        ListRow::new(title).detail(detail).state(item.row.clone())
                                    });
                                if let Some(at) = selection.items.first().copied().and_then(|i| records.get(i)) {
                                    *selected_id = Some(at.id.clone());
                                }
                            }
                            if let Some(record) = records.iter().find(|r| Some(&r.id) == selected_id.as_ref()) {
                                for s in &record.signers {
                                    let line = crate::i18n::fmt(
                                        tl!("{name} <{email}>: {state}"),
                                        &[("name", &s.name), ("email", &s.email), ("state", &signer_state_label(s.state))],
                                    );
                                    Text::new(line).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
                                }
                            }
                        }
                    }
                    true
                })
        };
        if let Some(i) = out.picked {
            chosen = Some(i);
        }
        if let Some(id) = &confirming {
            match chosen {
                Some(2) => self.cancel_request(id.clone()),
                Some(3) => self.confirming = None,
                _ => {}
            }
        } else if ready {
            match (chosen, selected) {
                (Some(2), _) => self.refresh(),
                (Some(3), Some(record)) => self.confirming = Some(record.id),
                (Some(4), Some(record)) => self.fetch(record),
                _ => {}
            }
        }
        out.closed.map(|_| DialogResult::Cancel)
    }
}

impl PdfCraftApp {
    /// Whether a signature-request provider is set. Everything of this feature is hidden until one is.
    pub(crate) fn signature_provider_set(&self) -> bool {
        !cfg!(target_arch = "wasm32") && provider::configured_program(Some(&self.signature_provider)).is_some()
    }

    fn provider_setting(&self) -> Option<String> {
        Some(self.signature_provider.clone()).filter(|s| !s.trim().is_empty())
    }

    /// File ▸ Request signatures…: the recipients dialog for the active document.
    pub(crate) fn open_request_signatures(&mut self) {
        let Some((_, id)) = self.active_ids() else { return };
        let document = match self.session.signature_request_document(id) {
            Ok(document) => document,
            Err(reason) => return self.notify_error(reason),
        };
        let (queue, _) = queue(self, "signature-request");
        let draft = Draft { title: document.title.clone(), ..Draft::default() };
        let dialog = RequestSignaturesDialog {
            id: dialog_id("request-signatures"),
            draft,
            document,
            setting: self.provider_setting(),
            registry: registry_path(self),
            queue,
            serial: 0,
            phase: RequestPhase::Checking,
            problem: None,
            attempt: None,
            started: false,
        };
        crate::dialogs::host::open(self, dialog);
    }

    /// File ▸ Signature requests…: the overview.
    pub(crate) fn open_signature_requests(&mut self) {
        let (queue, _) = queue(self, "signature-requests");
        let dialog = SignatureRequestsDialog {
            id: dialog_id("signature-requests"),
            setting: self.provider_setting(),
            registry: registry_path(self),
            queue,
            serial: 0,
            started: false,
            state: Overview::Checking,
            records: Vec::new(),
            selected: None,
            busy: None,
            notice: None,
            confirming: None,
            to_open: None,
        };
        crate::dialogs::host::open(self, dialog);
    }

    /// Opens the signed copy the overview fetched, as a new document.
    pub(crate) fn signature_requests_pass(&mut self, ctx: &egui::Context) {
        let Some((name, bytes)) = self.dialogs.get_mut::<SignatureRequestsDialog>().and_then(SignatureRequestsDialog::take_signed_copy) else {
            return;
        };
        if let Err(e) = self.open_bytes(ctx, &name, None, bytes) {
            self.notify_error(e);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::Arc;

    use craft::host::ManualJobs;
    use craft::menu::CommandRef;
    use egui_kittest::{
        Harness,
        kittest::{NodeT, Queryable},
    };
    use pdfcraft_testkit::fake_provider::FakeProvider;

    use super::*;

    const PDF: &[u8] = include_bytes!("../../tests/data/form.pdf");

    /// An app whose background jobs wait on `jobs` until the test runs them.
    fn app_on(jobs: Arc<ManualJobs>) -> PdfCraftApp {
        let info = craft::host::AppInfo { id: "pdfcraft", name: "PdfCraft", version: env!("CARGO_PKG_VERSION") };
        let host = craft::host::Host::builder(info).jobs(jobs).build();
        let (intake, _) = craft::platform::open::FileIntake::new(Wake::none());
        let clipboard = craft::platform::clipboard::Clipboard::new(craft::platform::clipboard::EventClipboard::new(|| 0, |_| Ok(0)));
        let watch = craft::platform::watch::FileWatch::new(Wake::none());
        let services = crate::AppServices::new(Wake::none(), clipboard, None, None, intake, watch);
        PdfCraftApp::with_host(Arc::new(host), services)
    }

    struct Setup {
        _dir: tempfile::TempDir,
        fake: FakeProvider,
        jobs: Arc<ManualJobs>,
        h: Harness<'static, PdfCraftApp>,
    }

    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeProvider::install(dir.path()).unwrap();
        let jobs = Arc::new(ManualJobs::new());
        let (program, registry, build_jobs) = (fake.program().to_string_lossy().into_owned(), dir.path().join("requests.json"), jobs.clone());
        let h = Harness::builder().with_size(egui::vec2(1200.0, 900.0)).build_eframe(move |cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = app_on(build_jobs);
            app.set_option(&cc.egui_ctx, "language", "en").unwrap();
            app.set_option(&cc.egui_ctx, "signature_provider", &program).unwrap();
            app.signature_registry_file = Some(registry);
            app.open_bytes(&egui::Context::default(), "agreement.pdf", None, PDF.to_vec()).unwrap();
            app
        });
        Setup { _dir: dir, fake, jobs, h }
    }

    /// Whether some element of the open dialog carries `text` in its label.
    fn shows(s: &Setup, text: &str) -> bool {
        s.h.query_all_by_label_contains(text).next().is_some()
    }

    /// Clicks into the field called `label` and types `text`, as a person does.
    fn type_in(s: &mut Setup, label: &str, text: &str) {
        s.h.get_by_label(label).click();
        s.h.run_steps(2);
        s.h.get_by_label(label).type_text(text);
        s.h.run_steps(3);
    }

    /// Lets every queued provider call run and the dialog take its answer.
    fn settle(s: &mut Setup) {
        s.h.run_steps(2);
        s.jobs.run_all();
        s.h.run_steps(3);
    }

    #[test]
    fn without_a_provider_the_feature_is_out_of_sight_and_starts_nothing() {
        let mut app = PdfCraftApp::for_unit_tests();
        let ctx = egui::Context::default();
        app.set_option(&ctx, "language", "en").unwrap();
        app.open_bytes(&ctx, "a.pdf", None, PDF.to_vec()).unwrap();
        if std::env::var_os(provider::PROVIDER_ENV).is_some() {
            return; // This environment names a provider of its own.
        }
        let listed = |app: &PdfCraftApp| {
            let bar = app.menu_bar(&ctx);
            ["file.request_signatures", "file.signature_requests"].map(|id| bar.find(&CommandRef::new(id)).is_some())
        };
        assert_eq!(listed(&app), [false, false], "no menu item without a provider");
        app.run_command(&ctx, "file.request_signatures");
        assert!(!app.modal_open(), "and opens no dialog");
        app.set_option(&ctx, "signature_provider", "/opt/some/provider").unwrap();
        assert_eq!(listed(&app), [true, true], "a set provider shows both items");
    }

    #[test]
    fn recipients_are_typed_sent_and_followed_to_the_signed_copy() {
        let mut s = setup();
        let ctx = s.h.ctx.clone();
        s.h.state_mut().run_command(&ctx, "file.request_signatures");
        settle(&mut s);
        assert!(s.fake.calls_of("describe").len() == 1, "the provider was asked once who it is");
        // Nothing is sent while the form is incomplete.
        assert!(s.h.get_by_label("Send request").accesskit_node().is_disabled());
        type_in(&mut s, "Name 1", "Ada Example");
        type_in(&mut s, "Email 1", "ada@example.org");
        s.h.get_by_label("Send request").click();
        settle(&mut s);
        let submits = s.fake.calls_of("submit");
        assert_eq!(submits.len(), 1, "one request was sent");
        assert!(
            submits[0].contains("ada@example.org") && submits[0].contains("\"send\":true") && submits[0].contains("\"title\":\"agreement\""),
            "{}",
            submits[0]
        );
        assert!(s.fake.last_document().unwrap().starts_with(b"%PDF-"));
        assert!(shows(&s, "was sent for signature"), "the screen says: was sent for signature");
        s.h.get_by_label("Close").click();
        s.h.run_steps(2);

        // The overview shows it, follows the provider and opens the signed copy.
        s.h.state_mut().run_command(&ctx, "file.signature_requests");
        settle(&mut s);
        assert!(shows(&s, "agreement"), "the screen says: agreement");
        s.fake.set_state("req-1", "signed").unwrap();
        s.h.get_by_label("Refresh").click();
        settle(&mut s);
        assert!(shows(&s, "Signed"), "the screen says: Signed");
        let before = s.h.state().views.len();
        s.h.get_by_label("Open signed PDF").click();
        settle(&mut s);
        assert_eq!(s.h.state().views.len(), before + 1, "the signed copy opened as a document");
    }

    #[test]
    fn cancelling_asks_twice_and_a_failure_is_shown_not_hidden() {
        let mut s = setup();
        let ctx = s.h.ctx.clone();
        s.h.state_mut().run_command(&ctx, "file.request_signatures");
        settle(&mut s);
        type_in(&mut s, "Name 1", "Ada Example");
        type_in(&mut s, "Email 1", "ada@example.org");
        s.fake.set_mode("fail").unwrap();
        s.h.get_by_label("Send request").click();
        settle(&mut s);
        assert!(shows(&s, "The fake service said no."), "the screen says: The fake service said no.");
        assert!(s.fake.calls_of("submit").len() <= 1, "the failed call is the only one");
        s.fake.set_mode("").unwrap();
        s.h.get_by_label("Send request").click();
        settle(&mut s);
        s.h.get_by_label("Close").click();
        s.h.run_steps(2);

        s.h.state_mut().run_command(&ctx, "file.signature_requests");
        settle(&mut s);
        s.h.get_by_label("Cancel request…").click();
        s.h.run_steps(2);
        assert_eq!(s.fake.state("req-1").as_deref(), Some("pending"), "one press only asks");
        s.h.get_by_label("Cancel this request").click();
        settle(&mut s);
        assert_eq!(s.fake.state("req-1").as_deref(), Some("cancelled"));
        assert!(shows(&s, "The request was cancelled"), "the screen says: The request was cancelled");
    }
}
