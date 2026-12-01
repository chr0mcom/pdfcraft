//! The signature-request tools against a fake provider program: no network, no real service.
#![cfg(unix)]

use pdfcraft_automation::{Automation, Content, ToolError};
use pdfcraft_testkit::fake_provider::FakeProvider;
use serde_json::{Value, json};

struct Setup {
    _dir: tempfile::TempDir,
    fake: FakeProvider,
    auto: Automation,
    doc: i64,
    work: std::path::PathBuf,
}

fn json_of(content: Vec<Content>) -> Value {
    match content.into_iter().next() {
        Some(Content::Json(v)) => v,
        other => panic!("expected JSON, got {other:?}"),
    }
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeProvider::install(dir.path()).unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let pdf = pdfcraft_testkit::Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>")
        .build();
    let path = work.join("lease.pdf");
    std::fs::write(&path, pdf).unwrap();
    let mut auto =
        Automation::new().with_signature_requests(Some(fake.program().to_string_lossy().into_owned()), Some(dir.path().join("requests.json")));
    let doc = json_of(auto.call("doc_open", &json!({ "path": path.to_string_lossy() })).unwrap())["doc"].as_i64().unwrap();
    Setup { _dir: dir, fake, auto, doc, work }
}

fn signers() -> Value {
    json!([{ "name": "Ada Example", "email": "ada@example.org", "order": 1 }, { "name": "Bo Example", "email": "bo@example.org", "order": 2 }])
}

#[test]
fn a_draft_is_created_followed_and_withdrawn() {
    let mut s = setup();
    let sent = json_of(s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "send": false, "signers": signers() })).unwrap());
    assert_eq!(sent["request"]["state"], "draft");
    assert_eq!(sent["request"]["title"], "lease", "the title is the document's name without .pdf");
    let id = sent["request"]["id"].as_str().unwrap().to_owned();
    assert!(s.fake.last_document().unwrap().starts_with(b"%PDF-"), "the provider got the document");
    assert!(s.fake.calls_of("submit")[0].contains("\"send\":false"), "nobody was invited");

    s.fake.set_state(&id, "partially_signed").unwrap();
    let listed = json_of(s.auto.call("sign_request_list", &json!({})).unwrap());
    assert_eq!(listed["requests"][0]["state"], "partially_signed");
    assert_eq!(listed["count"], 1);

    let cancelled = json_of(s.auto.call("sign_request_cancel", &json!({ "id": id })).unwrap());
    assert_eq!((cancelled["state"].as_str(), cancelled["listed"].as_bool()), (Some("cancelled"), Some(true)));
    let listed = json_of(s.auto.call("sign_request_list", &json!({ "refresh": false })).unwrap());
    assert_eq!(listed["requests"][0]["state"], "cancelled");
}

#[test]
fn nothing_is_sent_unless_the_caller_says_whether_to_invite_and_names_real_signers() {
    let mut s = setup();
    let missing = s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "signers": signers() })).unwrap_err();
    assert!(matches!(missing, ToolError::InvalidArgs(_)), "send is required: {missing}");
    let bad =
        s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "send": true, "signers": [{ "name": "X", "email": "nobody" }] })).unwrap_err();
    assert!(bad.to_string().contains("not an email address"), "{bad}");
    assert!(s.fake.calls().is_empty(), "no provider process ran for a request that was refused");
}

#[test]
fn the_signed_copy_is_written_once_and_only_when_it_exists() {
    let mut s = setup();
    let id = json_of(s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "send": true, "signers": signers() })).unwrap())["request"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = s.work.join("signed.pdf");
    let early = s.auto.call("sign_request_fetch", &json!({ "id": id, "out": out.to_string_lossy() })).unwrap_err();
    assert!(early.to_string().contains("Not signed yet."), "{early}");
    assert!(!out.exists(), "no file for a request that is not signed");

    s.fake.set_state(&id, "signed").unwrap();
    let fetched = json_of(s.auto.call("sign_request_fetch", &json!({ "id": id, "out": out.to_string_lossy() })).unwrap());
    assert!(std::fs::read(&out).unwrap().starts_with(b"%PDF-") && fetched["bytes"].as_u64().unwrap() > 0);
    let again = s.auto.call("sign_request_fetch", &json!({ "id": id, "out": out.to_string_lossy() })).unwrap_err();
    assert!(again.to_string().contains("already exists"), "{again}");
}

#[test]
fn the_fetched_file_stays_inside_the_root_and_the_provider_is_never_a_tool_argument() {
    let s = setup();
    let fake = s.fake.program().to_string_lossy().into_owned();
    let work = s.work.clone();
    let mut confined = Automation::new().with_root(&work).unwrap().with_signature_requests(Some(fake.clone()), Some(work.join("requests.json")));
    let error = confined.call("sign_request_fetch", &json!({ "id": "req-1", "out": "../escape.pdf" })).unwrap_err();
    assert!(error.to_string().contains("outside the allowed directory"), "{error}");
    let argument = confined.call("sign_request_provider", &json!({ "program": "/bin/sh" })).unwrap_err();
    assert!(matches!(argument, ToolError::InvalidArgs(_)), "a program path is not an argument: {argument}");
    assert!(s.fake.calls().is_empty());
}

#[test]
fn without_a_provider_every_tool_says_so_and_starts_nothing() {
    let mut auto = Automation::new().with_signature_requests(None, None);
    if std::env::var_os(pdfcraft_engine_env()).is_some() {
        return; // The developer's own provider is set in this environment: nothing to show.
    }
    let status = json_of(auto.call("sign_request_provider", &json!({})).unwrap());
    assert_eq!(status["configured"], false);
    let error = auto.call("sign_request_list", &json!({})).unwrap_err();
    assert!(error.to_string().contains("No signature-request provider is set"), "{error}");
}

fn pdfcraft_engine_env() -> &'static str {
    "PDFCRAFT_SIGNATURE_PROVIDER"
}

#[test]
fn a_provider_that_fails_is_reported_as_a_failure_never_as_a_request() {
    let mut s = setup();
    s.fake.set_mode("fail").unwrap();
    let error = s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "send": true, "signers": signers() })).unwrap_err();
    assert!(error.to_string().contains("The fake service said no."), "{error}");
    s.fake.set_mode("").unwrap();
    let listed = json_of(s.auto.call("sign_request_list", &json!({})).unwrap());
    assert_eq!(listed["count"], 0, "a failed request is not listed");
}

fn open(s: &mut Setup, name: &str, page: &str) -> i64 {
    let pdf = pdfcraft_testkit::Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj(format!("<< /Type /Page /Parent 2 0 R {page} >>"))
        .build();
    let path = s.work.join(name);
    std::fs::write(&path, pdf).unwrap();
    json_of(s.auto.call("doc_open", &json!({ "path": path.to_string_lossy() })).unwrap())["doc"].as_i64().unwrap()
}

fn field(signer: u64, page: u64, x: f64, y: f64) -> Value {
    json!({ "signer": signer, "page": page, "rect": { "x": x, "y": y, "width": 120.0, "height": 40.0 } })
}

fn submitted_fields(s: &Setup, call: usize) -> Value {
    let sent: Value = serde_json::from_str(s.fake.calls_of("submit")[call].trim_start_matches("submit ")).unwrap();
    sent["fields"].clone()
}

#[test]
fn signature_fields_reach_the_provider_and_read_back_in_the_list() {
    let mut s = setup();
    let fields = json!([field(0, 1, 20.0, 30.0), field(1, 1, 40.0, 200.0), field(1, 1, 40.0, 100.0)]);
    let sent = json_of(s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "send": true, "signers": signers(), "fields": fields })).unwrap());
    assert_eq!(sent["request"]["fields"].as_array().unwrap().len(), 3);
    let got = submitted_fields(&s, 0);
    assert_eq!(got[1]["signer"], 1);
    assert_eq!(got[1]["rect"]["y"], 200.0, "the rectangle goes through as given: the caller already speaks the protocol's frame");
    assert_eq!(got[0]["type"], "signature", "the type defaults to the one every provider knows");
    assert_eq!(got[0]["page_rotation"], 0);

    let listed = json_of(s.auto.call("sign_request_list", &json!({})).unwrap());
    let back = listed["requests"][0]["fields"].as_array().unwrap();
    assert_eq!(back.len(), 3, "the provider reported what it holds");
    assert!(back.iter().filter(|f| f["signer"] == 1).count() == 2, "two fields for one signer");
}

#[test]
fn a_field_the_provider_or_the_page_cannot_take_is_refused_before_anything_is_sent() {
    let mut s = setup();
    let call = |s: &mut Setup, fields: Value| {
        s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "send": true, "signers": signers(), "fields": fields })).unwrap_err().to_string()
    };

    assert!(call(&mut s, json!([field(5, 1, 0.0, 0.0)])).contains("signer 5 does not exist"));
    assert!(call(&mut s, json!([field(0, 3, 0.0, 0.0)])).contains("no page 3"));
    assert!(call(&mut s, json!([field(0, 1, 150.0, 0.0)])).contains("outside page 1"), "the page is 200 wide");
    let mut initials = field(0, 1, 0.0, 0.0);
    initials["type"] = json!("initials");
    assert!(call(&mut s, json!([initials])).contains("initials"), "a type the provider does not list");
    s.fake.set_field_capabilities(&[], false).unwrap();
    assert!(call(&mut s, json!([field(0, 1, 0.0, 0.0)])).contains("no fields at all"));
    assert!(s.fake.calls_of("submit").is_empty(), "no request reached the provider");
}

#[test]
fn a_rotated_page_needs_a_provider_that_places_fields_on_rotated_pages() {
    let mut s = setup();
    let rotated = open(&mut s, "turned.pdf", "/MediaBox [0 0 200 300] /Rotate 90");
    let args = |doc: i64| json!({ "doc": doc, "send": false, "signers": signers(), "fields": [field(0, 1, 170.0, 150.0)] });
    let error = s.auto.call("sign_request_submit", &args(rotated)).unwrap_err().to_string();
    assert!(error.contains("rotated"), "{error}");
    assert!(s.fake.calls_of("submit").is_empty());

    s.fake.set_field_capabilities(&["signature"], true).unwrap();
    s.auto.call("sign_request_submit", &args(rotated)).unwrap();
    assert_eq!(submitted_fields(&s, 0)[0]["page_rotation"], 90, "the document's rotation is told to the provider");
    // The page lies on its side: a field reaching to 290 is inside its 300 points of width, though not inside an upright page's 200.
    assert!(
        s.auto
            .call("sign_request_submit", &json!({ "doc": s.doc, "send": false, "signers": signers(), "fields": [field(0, 1, 170.0, 150.0)] }))
            .is_err()
    );
}

#[test]
fn the_page_frame_is_told_without_starting_a_provider() {
    let mut s = setup();
    let rotated = open(&mut s, "turned.pdf", "/MediaBox [100 100 300 400] /Rotate 270");
    let frame = json_of(s.auto.call("sign_request_pages", &json!({ "doc": rotated })).unwrap());
    let page = &frame["pages"][0];
    assert_eq!((page["width"].as_f64(), page["height"].as_f64(), page["rotation"].as_u64()), (Some(300.0), Some(200.0), Some(270)));
    assert!(s.fake.calls().is_empty());
}

#[test]
fn a_provider_without_fields_still_takes_a_request_without_them() {
    let mut s = setup();
    s.fake.set_field_capabilities(&[], false).unwrap();
    let info = json_of(s.auto.call("sign_request_provider", &json!({})).unwrap());
    assert_eq!(info["capabilities"]["field_types"], json!([]));
    assert!(s.auto.call("sign_request_submit", &json!({ "doc": s.doc, "send": false, "signers": signers() })).is_ok());
    assert!(!s.fake.calls_of("submit")[0].contains("fields"));
}
