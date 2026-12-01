//! The web build has no processes: the operation names and a folder type that is never created.

use std::path::Path;

use crate::Error;

#[derive(Clone, Copy, Debug)]
pub enum Operation {
    Describe,
    Submit,
    Status,
    Fetch,
    Cancel,
}

pub struct TempDir;

impl TempDir {
    pub fn create() -> Result<TempDir, Error> {
        Err(Error::Spawn("signature-request providers are not available on the web".into()))
    }

    pub fn path(&self) -> &Path {
        Path::new("")
    }
}
