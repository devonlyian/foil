use std::collections::BTreeMap;
use std::path::Path;

use foil_registry::packs::tools::{ToolId, unique_map};
use serde::{Deserialize, Serialize};

use crate::Revision;

const MAX_BYTES: usize = 256 * 1024;
const VERSION: u32 = 1;

/// The digests the user confirmed: one per tool, or two while its record is being replaced.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrustFile {
    version: u32,
    #[serde(deserialize_with = "unique_map")]
    pub(super) tools: BTreeMap<ToolId, Vec<Revision>>,
}

impl TrustFile {
    /// Empty if there is no file, `None` if it cannot be used and so must not be overwritten.
    pub(super) fn read(path: &Path) -> Option<Self> {
        let Some(bytes) = crate::bounded(path, MAX_BYTES).ok()? else {
            return Some(Self {
                version: VERSION,
                tools: BTreeMap::new(),
            });
        };
        let file: Self = serde_json::from_slice(&bytes).ok()?;
        (file.version == VERSION
            && file
                .tools
                .values()
                .all(|digests| (1..=2).contains(&digests.len())))
        .then_some(file)
    }

    pub(super) fn encode(&self) -> Option<Vec<u8>> {
        serde_json::to_vec(self)
            .ok()
            .filter(|bytes| bytes.len() <= MAX_BYTES)
    }

    pub(super) fn confirms(&self, id: &ToolId, digest: Revision) -> bool {
        self.tools
            .get(id)
            .is_some_and(|digests| digests.contains(&digest))
    }
}
