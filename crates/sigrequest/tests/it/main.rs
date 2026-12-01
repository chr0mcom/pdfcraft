//! The provider client against a fake provider program: no network, no real service.
#![cfg(unix)]

use std::time::Duration;

use pdfcraft_sigrequest::{
    Capabilities, Description, Error, Field, FieldRect, Provider, Record, Registry, RequestState, Signer, StatusEntry, SubmitRequest, new_token,
    refresh, submit_and_record,
};
use pdfcraft_testkit::fake_provider::FakeProvider;

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj << >> endobj\n%%EOF\n";

fn fake() -> (tempfile::TempDir, FakeProvider, Provider) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeProvider::install(dir.path()).unwrap();
    let provider = Provider::new(fake.program().to_path_buf()).unwrap();
    (dir, fake, provider)
}

/// What the fake says about itself, without starting it (so a test can show nothing ran).
fn desc() -> Description {
    Description {
        protocol: 1,
        name: "fake".into(),
        version: String::new(),
        display_name: None,
        capabilities: Capabilities {
            cancel: true,
            signing_order: true,
            draft: true,
            field_types: vec!["signature".into()],
            rotated_page_fields: false,
        },
    }
}

fn request(send: bool) -> SubmitRequest {
    SubmitRequest {
        client_token: new_token(),
        title: "Agreement".into(),
        send,
        signers: vec![
            Signer { name: "Ada Example".into(), email: "ada@example.org".into(), order: Some(1) },
            Signer { name: "Bo Example".into(), email: "bo@example.org".into(), order: Some(2) },
        ],
        fields: Vec::new(),
    }
}

#[test]
fn a_provider_describes_itself_and_the_request_reaches_it_with_the_document_by_path() {
    let (_dir, fake, provider) = fake();
    let description = provider.describe().unwrap();
    assert_eq!(description.label(), "Fake service");
    assert!(description.capabilities.cancel && description.capabilities.draft);

    let submitted = provider.submit(&desc(), &request(false), PDF).unwrap();
    assert_eq!(submitted.state, RequestState::Draft);
    assert_eq!(fake.last_document().unwrap(), PDF, "the provider read the document the host wrote");
    let sent = &fake.calls_of("submit")[0];
    assert!(!sent.contains("JVBER") && !sent.contains("%PDF"), "the document is not inside the JSON: {sent}");
    assert!(sent.contains("\"send\":false") && sent.contains("ada@example.org") && sent.contains("\"order\":2"), "{sent}");
    let path = sent.split("\"document_path\":\"").nth(1).and_then(|r| r.split('"').next()).unwrap();
    assert!(!std::path::Path::new(path).exists(), "the private copy of the document is gone after the call");
}

#[test]
fn inviting_signers_and_creating_a_draft_are_not_confused() {
    let (_dir, fake, provider) = fake();
    assert_eq!(provider.submit(&desc(), &request(true), PDF).unwrap().state, RequestState::Pending);
    // A provider that answers "pending" for a draft invited somebody nobody asked it to.
    fake.set_mode("lie-draft").unwrap();
    let error = provider.submit(&desc(), &request(false), PDF).unwrap_err();
    assert!(matches!(error, Error::Protocol(_)), "{error}");
    fake.set_mode("lie-state").unwrap();
    assert!(matches!(provider.submit(&desc(), &request(true), PDF), Err(Error::Protocol(_))), "an unknown state is not a success");
}

#[test]
fn a_request_that_breaks_the_protocol_never_starts_the_provider() {
    let (_dir, fake, provider) = fake();
    let mut bad = request(false);
    bad.signers[0].email = "not-an-address".into();
    assert!(matches!(provider.submit(&desc(), &bad, PDF), Err(Error::InvalidRequest(_))));
    assert!(matches!(provider.submit(&desc(), &request(false), b"not a pdf"), Err(Error::InvalidRequest(_))));
    assert!(fake.calls().is_empty(), "no process was started");
}

#[test]
fn status_answers_each_id_and_one_missing_request_does_not_hide_the_rest() {
    let (_dir, fake, provider) = fake();
    provider.submit(&desc(), &request(true), PDF).unwrap();
    fake.set_state("req-1", "partially_signed").unwrap();
    let entries = provider.status(&["req-1".into(), "req-9".into()]).unwrap();
    assert!(matches!(&entries[0], StatusEntry::Status(s) if s.state == RequestState::PartiallySigned && s.signers.len() == 1));
    assert!(matches!(&entries[1], StatusEntry::Failed { id, error } if id == "req-9" && error.code == "not_found"));
    assert!(matches!(provider.status(&[]), Err(Error::InvalidRequest(_))));
}

#[test]
fn the_signed_file_comes_back_only_when_there_is_one_and_it_is_a_pdf() {
    let (_dir, fake, provider) = fake();
    provider.submit(&desc(), &request(true), PDF).unwrap();
    let early = provider.fetch("req-1").unwrap_err();
    assert_eq!(early.provider_code(), Some("not_ready"));
    assert!(early.retryable());
    fake.set_state("req-1", "signed").unwrap();
    let bytes = provider.fetch("req-1").unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    fake.set_mode("fetch-not-pdf").unwrap();
    assert!(matches!(provider.fetch("req-1"), Err(Error::Protocol(_))), "a provider's text file is not a signed PDF");
}

#[test]
fn cancel_withdraws_an_open_request_and_leaves_a_signed_one_alone() {
    let (_dir, fake, provider) = fake();
    provider.submit(&desc(), &request(true), PDF).unwrap();
    assert_eq!(provider.cancel("req-1").unwrap(), RequestState::Cancelled);
    assert_eq!(fake.state("req-1").as_deref(), Some("cancelled"));
    provider.submit(&desc(), &request(true), PDF).unwrap();
    fake.set_state("req-2", "signed").unwrap();
    assert_eq!(provider.cancel("req-2").unwrap_err().provider_code(), Some("rejected"));
    assert_eq!(fake.state("req-2").as_deref(), Some("signed"));
}

#[test]
fn each_way_a_run_can_fail_is_reported_as_a_failure_with_its_cause() {
    let (_dir, fake, provider) = fake();
    fake.set_mode("fail").unwrap();
    let error = provider.describe().unwrap_err();
    assert_eq!(error.provider_code(), Some("auth_failed"));
    assert!(error.to_string().contains("The fake service said no."));

    fake.set_mode("crash").unwrap();
    assert!(matches!(provider.describe(), Err(Error::Failed { code: Some(9), stderr }) if stderr.contains("crashed")));

    fake.set_mode("garbage").unwrap();
    assert!(matches!(provider.describe(), Err(Error::Protocol(_))));

    fake.set_mode("flood").unwrap();
    assert!(matches!(provider.describe(), Err(Error::OutputTooLarge(_))), "output past the cap stops the run");

    fake.set_mode("hang").unwrap();
    let started = std::time::Instant::now();
    let error = provider.clone().with_timeout(Duration::from_millis(300)).describe().unwrap_err();
    assert!(matches!(error, Error::Timeout(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10), "the hanging provider was stopped");
}

#[test]
fn only_an_absolute_path_to_an_executable_file_is_a_provider() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    std::fs::write(&plain, "#!/bin/sh\n").unwrap();
    for bad in [std::path::PathBuf::from("relative-provider"), dir.path().to_path_buf(), dir.path().join("missing"), plain] {
        assert!(matches!(Provider::new(bad.clone()), Err(Error::BadProgram(_))), "{}", bad.display());
    }
    assert_eq!(
        pdfcraft_sigrequest::configured_program(Some("  /opt/provider  ")),
        Some(std::path::PathBuf::from("/opt/provider")),
        "the setting is trimmed"
    );
}

#[test]
fn a_sent_request_is_listed_and_refreshing_follows_the_provider() {
    let (dir, fake, provider) = fake();
    let description = provider.describe().unwrap();
    let registry = Registry::new(dir.path().join("list/requests.json"));
    let record = submit_and_record(&provider, &description, &registry, &request(true), PDF, "agreement.pdf").unwrap();
    assert_eq!((record.id.as_str(), record.state), ("req-1", RequestState::Pending));
    assert_eq!(registry.load().unwrap()[0].document, "agreement.pdf");

    fake.set_state("req-1", "signed").unwrap();
    let after = refresh(&provider, &description, &registry).unwrap();
    assert_eq!(after[0].state, RequestState::Signed);
    // A finished request is not asked about again.
    let calls = fake.calls_of("status").len();
    refresh(&provider, &description, &registry).unwrap();
    assert_eq!(fake.calls_of("status").len(), calls, "nothing unfinished: no process");

    // A request the provider no longer knows keeps its last state and says why it could not be read.
    registry
        .add(Record {
            id: "req-gone".into(),
            provider: description.name.clone(),
            title: "Gone".into(),
            document: "gone.pdf".into(),
            created: 1,
            state: RequestState::Pending,
            signers: Vec::new(),
            checked: None,
            updated_at: None,
            open_url: None,
            error: None,
            fields: Vec::new(),
        })
        .unwrap();
    let gone = refresh(&provider, &description, &registry).unwrap().into_iter().find(|r| r.id == "req-gone").unwrap();
    assert_eq!(gone.state, RequestState::Pending);
    assert_eq!(gone.error.as_deref(), Some("No such request."));
}

#[test]
fn a_request_that_could_not_be_listed_says_it_exists() {
    let (dir, _fake, provider) = fake();
    let description = provider.describe().unwrap();
    // The list's folder is a file, so the list can't be written.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let registry = Registry::new(blocker.join("requests.json"));
    let error = submit_and_record(&provider, &description, &registry, &request(true), PDF, "a.pdf").unwrap_err();
    assert!(error.to_string().contains("req-1") && error.to_string().contains("was created"), "{error}");
}

fn field(signer: usize, page: u32, rotation: u16) -> Field {
    Field::signature(signer, page, FieldRect { x: 72.0, y: 90.0, width: 200.0, height: 60.0 }, rotation)
}

#[test]
fn fields_reach_the_provider_in_the_protocols_shape_and_only_when_there_are_some() {
    let (_dir, fake, provider) = fake();
    let description = provider.describe().unwrap();
    assert!(description.capabilities.places("signature") && !description.capabilities.rotated_page_fields);

    provider.submit(&description, &request(false), PDF).unwrap();
    assert!(!fake.calls_of("submit")[0].contains("\"fields\""), "no fields, no member: an older provider never sees it");

    let mut with = request(false);
    with.fields = vec![field(0, 1, 0), field(1, 2, 0)];
    provider.submit(&description, &with, PDF).unwrap();
    let sent: serde_json::Value = serde_json::from_str(fake.calls_of("submit")[1].trim_start_matches("submit ")).unwrap();
    assert_eq!(sent["fields"][1]["signer"], 1);
    assert_eq!(sent["fields"][1]["type"], "signature");
    assert_eq!(sent["fields"][1]["page"], 2);
    assert_eq!(sent["fields"][0]["rect"]["width"], 200.0);
    assert_eq!(sent["fields"][0]["page_rotation"], 0);
}

#[test]
fn what_the_provider_did_not_advertise_is_refused_before_a_process_starts() {
    let (_dir, fake, provider) = fake();
    let mut with = request(false);
    with.fields = vec![field(0, 1, 0)];

    // No field types at all.
    let mut none = desc();
    none.capabilities.field_types.clear();
    let error = provider.submit(&none, &with, PDF).unwrap_err().to_string();
    assert!(error.contains("no fields"), "{error}");

    // A type the provider does not place.
    let mut other = with.clone();
    other.fields[0].kind = "initials".into();
    assert!(provider.submit(&desc(), &other, PDF).unwrap_err().to_string().contains("initials"));

    // A rotated page without the capability, and with it.
    let mut rotated = with.clone();
    rotated.fields[0].page_rotation = 90;
    let error = provider.submit(&desc(), &rotated, PDF).unwrap_err().to_string();
    assert!(error.contains("rotated"), "{error}");
    assert!(fake.calls().is_empty(), "nothing was started for any of them");
    let mut allowing = desc();
    allowing.capabilities.rotated_page_fields = true;
    provider.submit(&allowing, &rotated, PDF).unwrap();
}

#[test]
fn a_malformed_field_never_leaves_the_host() {
    let (_dir, fake, provider) = fake();
    for change in [
        (|f: &mut Field| f.signer = 5) as fn(&mut Field),
        |f| f.page = 0,
        |f| f.rect.width = 0.0,
        |f| f.rect.x = -1.0,
        |f| f.rect.y = f64::NAN,
        |f| f.page_rotation = 45,
        |f| f.kind = " ".into(),
    ] {
        let mut r = request(false);
        r.fields = vec![field(0, 1, 0)];
        change(&mut r.fields[0]);
        assert!(matches!(provider.submit(&desc(), &r, PDF), Err(Error::InvalidRequest(_))), "{:?}", r.fields);
    }
    assert!(fake.calls().is_empty());
}

#[test]
fn fields_the_provider_reports_back_are_read_and_a_strange_one_does_not_spoil_the_answer() {
    let (_dir, fake, provider) = fake();
    let description = provider.describe().unwrap();
    let mut with = request(true);
    with.fields = vec![field(0, 1, 0)];
    provider.submit(&description, &with, PDF).unwrap();
    let StatusEntry::Status(status) = provider.status(&["req-1".into()]).unwrap().remove(0) else { panic!("a status") };
    assert_eq!(status.fields, with.fields, "what was placed reads back");

    // An entry a newer provider shapes differently is left out; the request is still reported.
    let answer = serde_json::json!({ "id": "x", "state": "pending", "fields": [{ "signer": "first" }, { "signer": 0, "type": "signature", "page": 1,
        "rect": { "x": 1.0, "y": 2.0, "width": 3.0, "height": 4.0 } }] });
    let status: pdfcraft_sigrequest::RequestStatus = serde_json::from_value(answer).unwrap();
    assert_eq!(status.fields.len(), 1);
    drop(fake);
}

#[test]
fn a_provider_without_field_support_still_takes_a_request_without_fields() {
    let (_dir, fake, provider) = fake();
    fake.set_field_capabilities(&[], false).unwrap();
    let description = provider.describe().unwrap();
    assert!(description.capabilities.field_types.is_empty());
    assert_eq!(provider.submit(&description, &request(true), PDF).unwrap().state, RequestState::Pending);
    let mut with = request(true);
    with.fields = vec![field(0, 1, 0)];
    assert!(provider.submit(&description, &with, PDF).is_err());
}
