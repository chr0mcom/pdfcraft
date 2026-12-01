//! The local list of the requests this user sent: ids and what was last known of them, in one
//! JSON file in the user's data folder. The provider holds the truth; this list is how PdfCraft
//! finds its requests again.
//!
//! One process at a time is assumed: every change loads the file, edits it and writes it back
//! atomically, so a second PdfCraft changing it at the same moment could lose one change.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;
use crate::protocol::{Field, RequestState, SignerStatus};

/// The most requests the list keeps; the oldest finished ones make room.
pub const MAX_RECORDS: usize = 500;

/// The environment variable that names the registry file (for the command line, automation and tests).
pub const REGISTRY_ENV: &str = "PDFCRAFT_SIGNATURE_REQUESTS";

/// One request this user sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The id the provider chose.
    pub id: String,
    /// The provider's own name (`describe`): ids of another provider mean nothing to this one.
    pub provider: String,
    pub title: String,
    /// The name of the document that was sent.
    pub document: String,
    /// When the request was sent, in seconds since 1970.
    pub created: i64,
    pub state: RequestState,
    #[serde(default)]
    pub signers: Vec<SignerStatus>,
    /// When the state was last read from the provider, in seconds since 1970.
    #[serde(default)]
    pub checked: Option<i64>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub open_url: Option<String>,
    /// Why the last refresh of this request failed; absent when it worked.
    #[serde(default)]
    pub error: Option<String>,
    /// The signature fields the request has (as sent, or as the provider last reported them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    requests: Vec<Record>,
}

/// The list file.
#[derive(Clone, Debug)]
pub struct Registry {
    path: PathBuf,
}

/// The list file [`REGISTRY_ENV`] names, when it is set.
pub fn registry_env_path() -> Option<PathBuf> {
    std::env::var_os(REGISTRY_ENV).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Where the list lives by default: [`REGISTRY_ENV`] when set, else the platform's per-user data
/// folder. `None` where files are not kept.
pub fn default_registry_path() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(file) = registry_env_path() {
        return Some(file);
    }
    if cfg!(target_arch = "wasm32") {
        None
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support/PdfCraft/SignatureRequests/requests.json"))
    } else if cfg!(windows) {
        env("LOCALAPPDATA").map(|d| d.join("PdfCraft").join("SignatureRequests").join("requests.json"))
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local/share"))).map(|d| d.join("pdfcraft/signature-requests/requests.json"))
    }
}

impl Registry {
    pub fn new(path: PathBuf) -> Registry {
        Registry { path }
    }

    /// The default list ([`default_registry_path`]).
    pub fn default_location() -> Result<Registry, Error> {
        default_registry_path().map(Registry::new).ok_or_else(|| Error::Io("this build keeps no list of signature requests".into()))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every request in the list, oldest first. A list that does not exist yet is empty; one that
    /// can't be read is an error and is left untouched.
    pub fn load(&self) -> Result<Vec<Record>, Error> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::Io(format!("reading {} failed: {e}", self.path.display()))),
        };
        let file: File = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Io(format!("{} is not a list of signature requests ({e}); fix or remove it", self.path.display())))?;
        if file.version != 1 {
            return Err(Error::Io(format!("{} is of version {}, which this PdfCraft does not know", self.path.display(), file.version)));
        }
        Ok(file.requests)
    }

    /// Writes the list: to a new file beside it first, then moved into place.
    pub fn save(&self, records: &[Record]) -> Result<(), Error> {
        let io = |what: &str, e: std::io::Error| Error::Io(format!("{what} {} failed: {e}", self.path.display()));
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io("creating the folder of", e))?;
        }
        let file = File { version: 1, requests: records.to_vec() };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| Error::Io(format!("writing the list failed: {e}")))?;
        let temp = self.path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut out = options.open(&temp).map_err(|e| io("writing", e))?;
            out.write_all(&bytes).and_then(|()| out.sync_all()).map_err(|e| io("writing", e))?;
        }
        std::fs::rename(&temp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            io("replacing", e)
        })
    }

    /// Adds a request, making room first by dropping the oldest finished ones when the list is full.
    pub fn add(&self, record: Record) -> Result<(), Error> {
        let mut records = self.load()?;
        records.retain(|r| !(r.id == record.id && r.provider == record.provider));
        while records.len() >= MAX_RECORDS {
            let Some(oldest_final) = records.iter().position(|r| r.state.is_final()) else {
                return Err(Error::Io(format!("the list already holds {MAX_RECORDS} unfinished requests")));
            };
            records.remove(oldest_final);
        }
        records.push(record);
        self.save(&records)
    }

    /// Changes the request `id` of `provider` with `change`; `false` when the list has no such request.
    pub fn update(&self, provider: &str, id: &str, change: impl FnOnce(&mut Record)) -> Result<bool, Error> {
        let mut records = self.load()?;
        let Some(record) = records.iter_mut().find(|r| r.id == id && r.provider == provider) else { return Ok(false) };
        change(record);
        self.save(&records)?;
        Ok(true)
    }

    /// Takes the request out of the list (it stays with the provider).
    pub fn remove(&self, provider: &str, id: &str) -> Result<bool, Error> {
        let mut records = self.load()?;
        let before = records.len();
        records.retain(|r| !(r.id == id && r.provider == provider));
        if records.len() == before {
            return Ok(false);
        }
        self.save(&records)?;
        Ok(true)
    }
}

/// Seconds since 1970 now (0 if the clock is before it).
pub(crate) fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, state: RequestState) -> Record {
        Record {
            id: id.into(),
            provider: "p".into(),
            title: id.into(),
            document: "d.pdf".into(),
            created: 1,
            state,
            signers: Vec::new(),
            checked: None,
            updated_at: None,
            open_url: None,
            error: None,
            fields: Vec::new(),
        }
    }

    #[test]
    fn a_missing_list_is_empty_and_a_damaged_one_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::new(dir.path().join("sub/requests.json"));
        assert!(registry.load().unwrap().is_empty());
        registry.add(record("a", RequestState::Pending)).unwrap();
        assert_eq!(registry.load().unwrap().len(), 1);
        std::fs::write(registry.path(), b"{ not json").unwrap();
        assert!(matches!(registry.load(), Err(Error::Io(_))));
        assert!(matches!(registry.add(record("b", RequestState::Draft)), Err(Error::Io(_))), "a damaged list is not overwritten");
        assert_eq!(std::fs::read(registry.path()).unwrap(), b"{ not json");
    }

    #[test]
    fn a_full_list_drops_the_oldest_finished_request_and_never_an_open_one() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::new(dir.path().join("r.json"));
        let mut records: Vec<Record> = (0..MAX_RECORDS).map(|i| record(&format!("open{i}"), RequestState::Pending)).collect();
        records[3].state = RequestState::Signed;
        registry.save(&records).unwrap();
        registry.add(record("new", RequestState::Pending)).unwrap();
        let ids: Vec<String> = registry.load().unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), MAX_RECORDS);
        assert!(!ids.contains(&"open3".to_owned()) && ids.contains(&"new".to_owned()));
        assert!(registry.add(record("one-too-many", RequestState::Pending)).is_err(), "unfinished requests are never dropped");
    }

    #[test]
    fn requests_of_another_provider_are_not_touched_by_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Registry::new(dir.path().join("r.json"));
        registry.add(record("x", RequestState::Pending)).unwrap();
        assert!(!registry.update("other", "x", |r| r.state = RequestState::Signed).unwrap());
        assert_eq!(registry.load().unwrap()[0].state, RequestState::Pending);
        assert!(registry.update("p", "x", |r| r.state = RequestState::Signed).unwrap());
        assert_eq!(registry.load().unwrap()[0].state, RequestState::Signed);
    }
}
