mod pi;
pub(crate) mod wings;

use crate::{Error, Session};
use std::{fs::File, io::BufReader, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionFormat {
    Wings,
    Pi,
}

pub fn import(path: impl AsRef<Path>, format: SessionFormat) -> Result<Session, Error> {
    let reader = BufReader::new(File::open(path)?);
    match format {
        SessionFormat::Wings => wings::decode(reader),
        SessionFormat::Pi => pi::decode(reader),
    }
}
