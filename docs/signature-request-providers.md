# Signature requests through a provider

PdfCraft can send the open PDF to other people for signature, follow the requests and open the
signed copy. It does this through a **provider**: a separate program that you choose and that talks
to your signing service. PdfCraft itself has no network code, no credentials and no knowledge of any
service. It starts the provider as a child process and exchanges JSON with it, the way the
Tesseract integration runs `tesseract` (`crates/ocr/src/tesseract.rs`).

The feature is **off by default**. With no provider set it is invisible (no menu entries, no
commands that run) and PdfCraft starts no process.

Nothing here makes a statement about the legal standing of a signature (eIDAS and similar): that
is the provider's and the service's business.

## Setting it up

1. Install a provider program (any program that implements the protocol below) and note the full
   path of its executable.
2. In **Preferences ▸ Signature requests**, enter that path in *Provider program*. It must be an
   absolute path to an existing, executable file; the page says what is wrong when it is not.
   The setting is kept in `config.toml` (`[signature] request_provider`).
3. **File ▸ Request signatures…** and **File ▸ Signature requests…** now appear. Clearing the box
   hides them again.

The command line and the automation tools have no Preferences: they read the environment
variable `PDFCRAFT_SIGNATURE_PROVIDER` (the app uses it too when the box is empty). The provider
holds its own credentials and settings; PdfCraft never sees them.

## Using it

- **File ▸ Request signatures…** asks for a title and the recipients (name, email and, if the
  provider supports an order, a signing order). *Send request* invites the signers; *Only create a
  draft* creates the request without inviting anybody, to finish in the service. The dialog says
  what the provider answered; a failure is shown with its reason and your input stays. The document
  that is sent is the one as Save would write it now, edits included. A password-protected
  document is refused with that reason.
- **Place signature fields…** (in the same dialog) appears only when the provider says which field
  types it places. It shows the page; pick a signer, then draw a rectangle where that person signs
  (or press *Add field*), move it by dragging or with the arrow keys, resize it by its corner handle
  or with Alt and the arrow keys, delete it with Delete or *Delete selected field*. Each field shows
  its signer's number and name, and signers differ in outline pattern as well as colour. Only the
  field types the provider lists are offered, and a page that is turned (`/Rotate`) takes fields only
  when the provider says it can place them there; the step says so instead of dropping the field.
  A signer without a field still signs, but without a visible signature the sender placed: the dialog
  says so, naming the people, before you send. Several fields for one signer are allowed.
- **File ▸ Signature requests…** lists the requests sent from this computer with their state and
  each signer's. *Refresh* asks the provider again, *Cancel request…* withdraws the selected
  request after a second confirmation, and *Open signed PDF* fetches the signed copy and opens it as a
  new document once the request is signed.
- Everything works by keyboard: the dialogs are ordinary framework dialogs (Tab and Shift+Tab move
  through the fields and buttons, Enter in the recipients form does not send, Esc closes).

The list of requests is a JSON file in the data folder (`SignatureRequests/requests.json` next
to the other per-user data; `PDFCRAFT_SIGNATURE_REQUESTS` names another file). It holds each
request's id, title, document name and the last known states, never a document or a credential.
The provider holds the truth: a request the provider no longer knows keeps its last state and
shows why it could not be refreshed.

## Automation

Every function is also a tool (`pdfcraft-cli run`, `pdfcraft-cli mcp`):

| tool | does |
|---|---|
| `sign_request_provider` | whether a provider is set, and what it says about itself (including `field_types` and `rotated_page_fields`) |
| `sign_request_pages` | `doc`, `pages?`: each page's visible area in the frame fields use (`width`, `height` in points as shown, `rotation`); starts no process |
| `sign_request_submit` | `doc`, `send` (required), `signers[{name, email, order?}]`, `title?`, `fields?[{signer, type?, page, rect{x,y,width,height}, page_rotation?}]`: send the open document, or create a draft. `signer` indexes `signers` from 0, `page` counts from 1, `rect` is in the protocol's frame (see "Signature fields"); the page's rotation is filled in from the document and a field outside its page is refused |
| `sign_request_list` | `refresh?` (default true): the requests with their states |
| `sign_request_cancel` | `id`: withdraw a request |
| `sign_request_fetch` | `id`, `out`: write the signed PDF to a new file |

No tool takes a program path: the provider is the user's setting only. `out` is held to the
automation roots like every other output.

## Protocol

This document is the contract between a host application (PdfCraft) and a
*signature-request provider*: a separate executable that sends a PDF to other
people for signature, reports progress and hands back the signed PDF. It does
not mention any particular signing service and a provider for any service can
implement it. The host needs no network code and no credentials: it starts the
provider as a child process and exchanges JSON with it.

The key words MUST, MUST NOT, SHOULD and MAY are used as in RFC 2119.

### Process model

- The host runs `<program> <operation>` with no further arguments. The
  operations are `describe`, `submit`, `status`, `fetch` and `cancel`.
- The host writes exactly one JSON object (UTF-8, at most 1 MiB) to the
  provider's stdin and closes it. The provider reads it to the end.
- On success the provider writes exactly one JSON object followed by a newline
  to stdout and exits with code 0. The host accepts at most 1 MiB of stdout.
- On failure the provider exits with a code other than 0 and, when it can,
  writes an error object (see "Errors") to stdout.
- stderr is for diagnostics only. The host may show the tail of it to the user
  when a run fails; the host reads at most 64 KiB of it.
- The host kills a run that exceeds its time limit (`describe` and `status`:
  30 s; `cancel`: 60 s; `submit` and `fetch`: 180 s). A provider SHOULD enforce
  shorter limits of its own and answer with the error code `timeout`.
- The host takes the program path from its own settings, never from document
  data. Credentials, if the provider needs any, are the provider's own business
  (its own configuration, the operating system's key store). They MUST NOT
  appear in arguments, stdin, stdout, stderr or log output.
- Both sides ignore JSON object members they do not know. A member documented
  as optional MAY be absent or `null`.

### Versioning

Every request carries `"protocol": 1`. A provider that does not support the
requested version answers with the error code `unsupported_protocol`. Version 1
is the only version.

**Signature fields are an addition inside version 1, not a new version.** They
are optional in both directions: `describe` may list `field_types`, and `submit`
may carry `fields`. A host that sends no `fields` works with every provider,
old or new. A host sends `fields` only after `describe` advertised the type, so
a provider that predates fields (and would ignore the unknown member) is never
given any. A provider that does not advertise `field_types` and still receives
`fields` answers `unsupported`.

### Common value types

- **Request id** (`id`): an opaque, non-empty string of at most 256 characters
  that the provider chose when it accepted a request. The host stores it and
  passes it back unchanged.
- **Absolute path**: the host only sends absolute paths. A provider MUST reject
  relative paths with `invalid_request`.
- **Request state** (`state`), one of:
  `draft` (created, nobody has been asked yet), `pending` (waiting for
  signers), `partially_signed`, `signed` (complete, the signed PDF can be
  fetched), `failed` (declined, expired or otherwise ended without all
  signatures), `cancelled` (withdrawn).
- **Signer state**: one of `waiting`, `signed`, `declined`.
- **Timestamp**: RFC 3339 string.

### `describe`

Request: `{ "protocol": 1 }`

Response:

    {
      "protocol": 1,
      "name": "example-provider",
      "version": "0.1.0",
      "display_name": "Example service",
      "capabilities": {
        "cancel": true, "signing_order": true, "draft": true,
        "field_types": ["signature"], "rotated_page_fields": false
      }
    }

- `name` and `version` identify the program. `display_name` is the label the
  host shows to the user for this provider (optional; the host falls back to
  `name`).
- `capabilities` (all optional, default `false`):
  - `cancel`: the provider implements `cancel`.
  - `signing_order`: the provider passes `order` on to the service. Whether
    the service enforces it can depend on its configuration and may only show
    when a request is created; see `submit`.
  - `draft`: `submit` with `"send": false` creates a draft.
  - `field_types`: an array of the field types the provider can place (see
    "Signature fields"). Absent or empty: the provider takes no `fields`. A
    provider lists only types that really work for the signer: a type the
    service accepts but the signer cannot complete MUST NOT be listed.
  - `rotated_page_fields`: the provider can place fields on pages whose
    `/Rotate` is not 0. Default `false`.
- `describe` MUST work without network access and without credentials, so a
  host can check a freshly configured provider.

### `submit`

Creates a signature request for one PDF.

Request:

    {
      "protocol": 1,
      "client_token": "b3a1c0de-2a8a-4a39-9d5e-0f6e8f3d7c11",
      "title": "Rental agreement",
      "document_path": "/absolute/path/to/document.pdf",
      "send": true,
      "signers": [
        { "name": "Ada Example", "email": "ada@example.org", "order": 1 },
        { "name": "Bo Example",  "email": "bo@example.org",  "order": 2 }
      ]
    }

- `client_token`: a string of 8 to 128 characters (letters, digits, `-`, `_`)
  that the host generates once per user action and repeats unchanged when it
  retries that same action. A provider MUST NOT create a second request for a
  token it already used successfully; it returns the earlier result instead. A
  provider SHOULD, when a previous attempt with the same token ended without a
  known outcome (timeout, lost connection), look for the request on the service
  before it creates one.
- `title`: a name for the request, 1 to 200 characters, not an invitation text.
- `document_path`: a readable PDF file. The provider MUST NOT modify or delete
  it.
- `fields`: optional array of signature fields, see "Signature fields".
- `send`: `true` asks the provider to invite the signers now; `false` creates a
  draft that invites nobody (`describe` must have advertised `draft`, otherwise
  the provider answers `unsupported`). Absent means `false`.
- `signers`: 1 to 50 entries. `name`: 1 to 200 characters. `email`: a plausible
  address, at most 254 characters. `order`: optional integer from 1. Either
  every signer has an `order` or none has (otherwise `invalid_request`).
  Signers with the same `order` sign in parallel; signers with a lower `order`
  sign first. If no signer has an `order`, nobody waits for anybody. A provider
  MUST NOT silently ignore an `order`: when it cannot honour it, because it did
  not advertise `signing_order` or because the service it talks to is
  configured not to enforce an order, it answers `unsupported` and leaves no
  request behind (it removes what it already created).

Response:

    {
      "id": "provider-chosen-id",
      "state": "pending",
      "signers": [
        { "name": "Ada Example", "email": "ada@example.org", "state": "waiting", "order": 1 }
      ],
      "open_url": "https://service.example/requests/provider-chosen-id"
    }

- `state` is `draft` when `send` was false, otherwise `pending`.
- `open_url` is optional: a web page where the user can follow or finish the
  request (for a draft, where it can be completed or sent). The host MAY show
  it; it MUST NOT open it without an action by the user.
- With `fields`, the provider creates the request, places the fields and only
  then invites the signers. If any step fails, it removes what it created and
  answers with an error: nobody is invited to a request without its fields and
  nothing half-finished stays behind. (A failure while inviting cannot always
  tell whether an invitation went out; removing the request is still the rule.)
- A response never reports success for something that did not happen: a
  provider that could create the request but not invite the signers answers
  with an error, not with `pending`.

### Signature fields

A field marks where one signer signs. Fields are optional per signer: a signer
without a field still signs, just without a visible mark placed by the sender.
The host tells its user so before sending.

    "fields": [
      { "signer": 0, "type": "signature", "page": 1,
        "rect": { "x": 72, "y": 90, "width": 200, "height": 60 },
        "page_rotation": 0 }
    ]

- `signer`: 0-based index into `signers`.
- `type`: one of the provider's advertised `field_types`. Only `signature` is
  defined in this version: a mark where the signer's signature appears.
  Providers MAY define further type names; a host offers only what `describe`
  lists. Any other type is answered with `unsupported` **before** anything is
  created.
- `page`: the page number, counted from 1 in page order.
- `rect`: the field's rectangle in **PDF points** (1/72 inch; `UserUnit` is
  ignored), measured on the page **as a viewer shows it**: after the page's
  `/Rotate` is applied, with the origin at the **bottom-left corner of the
  visible page area** and `y` growing upwards. The visible page area is the
  page's `CropBox` intersected with its `MediaBox` (the `MediaBox` when there
  is no `CropBox`). So a page whose MediaBox starts at `100 100`, or whose
  CropBox is smaller, still counts from the bottom-left of what the user sees,
  and rotation never changes the meaning of "left", "right", "up" and "down".
  `x`, `y` are the lower-left corner, `width` and `height` are positive. The
  rectangle lies inside the visible page area; a provider MAY refuse one that
  does not (`invalid_request`).
- `page_rotation`: optional, the page's `/Rotate` (0, 90, 180 or 270;
  default 0). The `rect` is already in the visible frame; the member lets a
  provider whose service works in the unrotated frame convert, or refuse. A
  provider without `rotated_page_fields` answers `unsupported` for a field
  whose `page_rotation` is not 0.
- At most 200 fields. Several fields for one signer and fields for several
  signers are allowed unless the provider says otherwise by refusing them with
  `unsupported`.

`status` MAY report the fields as the service holds them (same shape, same
frame), which lets a host or a test read back what was placed.

### `status`

Request: `{ "protocol": 1, "ids": ["id-1", "id-2"] }` with 1 to 100 ids.

Response:

    {
      "requests": [
        {
          "id": "id-1",
          "state": "partially_signed",
          "title": "Rental agreement",
          "signers": [
            { "name": "Ada Example", "email": "ada@example.org", "state": "signed", "order": 1 },
            { "name": "Bo Example",  "email": "bo@example.org",  "state": "waiting", "order": 2 }
          ],
          "fields": [ { "signer": 0, "type": "signature", "page": 1,
                        "rect": { "x": 72, "y": 90, "width": 200, "height": 60 } } ],
          "updated_at": "2026-12-01T10:15:00Z",
          "open_url": "https://service.example/requests/id-1"
        },
        { "id": "id-2", "error": { "code": "not_found", "message": "No such request." } }
      ]
    }

- The answer holds exactly one entry per requested id, in the same order. An
  entry is either a request object or an `error` object for that id. One bad id
  does not fail the whole call; the exit code is 0 as long as the provider
  could answer at all.
- `title`, `fields`, `updated_at`, `open_url` and `order` are optional.

### `fetch`

Hands back the signed PDF of a completed request.

Request:

    { "protocol": 1, "id": "id-1", "destination_path": "/absolute/path/to/new-file.pdf" }

Response:

    { "id": "id-1", "path": "/absolute/path/to/new-file.pdf", "bytes": 123456 }

- The host passes a path that does not exist yet, inside a directory only the
  user can write to. The provider MUST create the file exclusively (it fails
  with `io_error` if the file exists) and MUST NOT write anywhere else. If the
  fetch fails, the provider removes a partial file it created.
- A request that is not `signed` yet answers with the error code `not_ready`.
- The provider checks that what it wrote is a PDF (starts with `%PDF-`) and
  answers `provider_error` otherwise.

### `cancel`

Request: `{ "protocol": 1, "id": "id-1" }`

Response: `{ "id": "id-1", "state": "cancelled" }`

- Only providers that advertise `cancel` implement it; others answer
  `unsupported`.
- A request that is already `signed` MUST NOT be cancelled and destroyed: the
  provider answers `rejected`. Cancelling a request that is already
  `cancelled` is not an error.
- "Cancelled" means the signers can no longer sign. Whether the service keeps
  or deletes its record is the provider's business, and it SHOULD document it.

### Errors

    { "error": { "code": "auth_failed", "message": "The service rejected the credentials.", "retryable": false } }

- `code`: one of the values below. A host treats an unknown code like
  `provider_error`.
- `message`: one short sentence for people, in English, without secrets and
  without document contents.
- `retryable` (optional, default `false`): `true` when repeating the same call
  later may succeed (network trouble, service busy).

| code | meaning |
|---|---|
| `invalid_request` | The request was malformed or violated a rule above. |
| `unsupported_protocol` | The requested protocol version is not supported. |
| `unsupported` | The provider does not implement this operation or option. |
| `not_configured` | The provider has no usable configuration or credentials. |
| `auth_failed` | The service rejected the credentials. |
| `not_found` | The request id is unknown to the service. |
| `not_ready` | The operation needs a state the request has not reached yet. |
| `rejected` | The service refused the content or the operation (policy, validation, wrong state). |
| `network` | The service could not be reached. |
| `timeout` | The service did not answer in time. |
| `io_error` | A local file could not be read or written. |
| `provider_error` | Anything else that went wrong on the service side. |
| `internal` | A bug in the provider. |

### Security expectations on the host

These are requirements for a host that implements this protocol; the provider
can rely on them.

- No provider is configured by default and the host starts no process until the
  user configured one.
- The program path is an absolute path to an existing executable file, set by
  the user. It is never derived from a document.
- Documents are handed over by path in a directory only the user can access,
  and removed afterwards.
- Output and run time are limited as described above. A run that violates the
  limits is a failed run, and the host reports it as such.
- The host never presents a failed, truncated or unparseable run as success.

## Where the code is

- `crates/sigrequest`: the protocol types and their checks, the process runner (time limits,
  output caps; compiled out for wasm32) and the request list.
- `crates/engine/src/signature_requests.rs`: the document that is sent, and the page geometry of
  signature fields (`PageFrame`, `PageView`: from the view to the protocol's frame under zoom,
  rotation and CropBox, tested without a window).
- `crates/automation/src/signature_requests.rs`: the tools.
- `crates/ui-egui/src/dialogs/signature_requests_ui.rs`: the two dialogs;
  `signature_fields_ui.rs`: the placement step.
- `crates/testkit/src/fake_provider.rs`: a fake provider (a shell script) the tests run; no test
  needs a network or a real service.
