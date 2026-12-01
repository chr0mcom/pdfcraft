//! A stand-in signature-request provider for tests: a small shell script that speaks protocol
//! version 1 without any network, keeps its requests as files in a folder, and records what the
//! host sent. Unix only, like the other tests that run a program.
//!
//! The folder holds the script's world: `calls.log` (one line per call: operation, then the JSON the host
//! wrote), `mode` (what the next calls do instead of working: `fail`, `crash`, `garbage`, `flood`, `hang`,
//! `lie-draft`, `lie-state`, `fetch-not-pdf`), `req-<n>.state` (the state of request `n`), `req-<n>.fields`
//! (the `fields` array a `submit` carried, reported back by `status`), `caps` (the capability members
//! `describe` adds: by default `"field_types":["signature"]`, see [`FakeProvider::set_field_capabilities`])
//! and `signed.pdf` (what `fetch` hands back).

use std::path::{Path, PathBuf};

/// The fake provider installed in a folder.
pub struct FakeProvider {
    dir: PathBuf,
    program: PathBuf,
}

const SCRIPT: &str = r#"#!/bin/sh
DIR='@DIR@'
op="$1"
input=$(cat)
printf '%s %s\n' "$op" "$input" >> "$DIR/calls.log"
mode=$(cat "$DIR/mode" 2>/dev/null)
case "$mode" in
  fail) printf '{"error":{"code":"auth_failed","message":"The fake service said no.","retryable":false}}'; exit 3;;
  crash) echo "the fake provider crashed" >&2; exit 9;;
  garbage) echo "this is not json"; exit 0;;
  flood) head -c 3000000 /dev/zero | tr '\0' 'x'; exit 0;;
  hang) sleep 600; exit 0;;
esac
field() { printf '%s' "$input" | grep -o "\"$1\":\"[^\"]*\"" | head -1 | cut -d'"' -f4; }
case "$op" in
  describe)
    caps=$(cat "$DIR/caps" 2>/dev/null || echo ',"field_types":["signature"]')
    printf '{"protocol":1,"name":"fake","version":"0.0.1","display_name":"Fake service","capabilities":{"cancel":true,"signing_order":true,"draft":true%s}}' "$caps";;
  submit)
    n=$(cat "$DIR/counter" 2>/dev/null || echo 0); n=$((n+1)); echo "$n" > "$DIR/counter"
    path=$(field document_path)
    head -c 5 "$path" > "$DIR/last-document-head"
    cp "$path" "$DIR/last-document.pdf"
    if printf '%s' "$input" | grep -q '"send":true'; then state=pending; else state=draft; fi
    [ "$mode" = lie-draft ] && state=pending
    [ "$mode" = lie-state ] && state=teleported
    echo "$state" > "$DIR/req-$n.state"
    title=$(field title)
    echo "$title" > "$DIR/req-$n.title"
    printf '%s' "$input" | sed -n 's/.*"fields":\(\[[^]]*\]\),"protocol".*/\1/p' > "$DIR/req-$n.fields"
    printf '{"id":"req-%s","state":"%s","signers":[],"open_url":"https://service.invalid/requests/req-%s"}' "$n" "$state" "$n";;
  status)
    ids=$(printf '%s' "$input" | sed 's/.*"ids":\[\([^]]*\)\].*/\1/' | tr -d '"' | tr ',' ' ')
    out=''
    for id in $ids; do
      [ -n "$out" ] && out="$out,"
      if [ -f "$DIR/$id.state" ]; then
        fields=''
        [ -s "$DIR/$id.fields" ] && fields=",\"fields\":$(cat "$DIR/$id.fields")"
        out="$out{\"id\":\"$id\",\"state\":\"$(cat "$DIR/$id.state")\",\"signers\":[{\"name\":\"Ada Example\",\"email\":\"ada@example.org\",\"state\":\"waiting\"}]$fields}"
      else
        out="$out{\"id\":\"$id\",\"error\":{\"code\":\"not_found\",\"message\":\"No such request.\"}}"
      fi
    done
    printf '{"requests":[%s]}' "$out";;
  fetch)
    id=$(field id); dest=$(field destination_path)
    if [ "$(cat "$DIR/$id.state" 2>/dev/null)" != signed ]; then
      printf '{"error":{"code":"not_ready","message":"Not signed yet.","retryable":true}}'; exit 1
    fi
    if [ "$mode" = fetch-not-pdf ]; then echo "plain text" > "$dest"; else cp "$DIR/signed.pdf" "$dest"; fi
    printf '{"id":"%s","path":"%s","bytes":1}' "$id" "$dest";;
  cancel)
    id=$(field id)
    case "$(cat "$DIR/$id.state" 2>/dev/null)" in
      '') printf '{"error":{"code":"not_found","message":"No such request."}}'; exit 1;;
      signed) printf '{"error":{"code":"rejected","message":"Already signed."}}'; exit 1;;
    esac
    echo cancelled > "$DIR/$id.state"
    printf '{"id":"%s","state":"cancelled"}' "$id";;
  *) printf '{"error":{"code":"unsupported","message":"unknown operation"}}'; exit 2;;
esac
"#;

impl FakeProvider {
    /// Writes the script into `dir` (which must exist) and makes it executable.
    #[cfg(unix)]
    pub fn install(dir: &Path) -> std::io::Result<FakeProvider> {
        use std::os::unix::fs::PermissionsExt;
        let dir = dir.to_path_buf();
        let program = dir.join("fake-provider");
        let script = SCRIPT.replace("@DIR@", &dir.to_string_lossy());
        std::fs::write(&program, script)?;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))?;
        let signed = crate::Pdf::new()
            .obj("<< /Type /Catalog /Pages 2 0 R >>")
            .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
            .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>")
            .build();
        std::fs::write(dir.join("signed.pdf"), signed)?;
        Ok(FakeProvider { dir, program })
    }

    /// The program to configure.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The script's folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What the next calls do (see the module docs); empty restores normal work.
    pub fn set_mode(&self, mode: &str) -> std::io::Result<()> {
        std::fs::write(self.dir.join("mode"), mode)
    }

    /// What `describe` says about fields: the types it places (none: it takes no fields) and whether it
    /// places them on rotated pages.
    pub fn set_field_capabilities(&self, types: &[&str], rotated_pages: bool) -> std::io::Result<()> {
        let list: Vec<String> = types.iter().map(|t| format!("\"{t}\"")).collect();
        let caps = if types.is_empty() && !rotated_pages {
            String::new()
        } else {
            format!(",\"field_types\":[{}],\"rotated_page_fields\":{rotated_pages}", list.join(","))
        };
        std::fs::write(self.dir.join("caps"), caps)
    }

    /// Moves request `id` (as `req-1`) to `state`.
    pub fn set_state(&self, id: &str, state: &str) -> std::io::Result<()> {
        std::fs::write(self.dir.join(format!("{id}.state")), state)
    }

    /// The state of request `id`, if it exists.
    pub fn state(&self, id: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(format!("{id}.state"))).ok().map(|s| s.trim().to_owned())
    }

    /// Every call so far, one `"<operation> <json>"` per entry.
    pub fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("calls.log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// The calls of one operation.
    pub fn calls_of(&self, operation: &str) -> Vec<String> {
        self.calls().into_iter().filter(|c| c.starts_with(&format!("{operation} "))).collect()
    }

    /// The document of the last `submit`, as the provider read it.
    pub fn last_document(&self) -> Option<Vec<u8>> {
        std::fs::read(self.dir.join("last-document.pdf")).ok()
    }
}
