//! What every memory eval reads: the database and root of the project or of a generated C2 store (47-17 adds the tier runner).

use std::path::PathBuf;
use std::sync::Arc;

use teff_gate::ask::Asker;
use teff_store::Db;

use crate::config::Settings;

/// The inputs of one eval run; `db` and `root` are a project's or those of the C2 store of `seed` and `size`, and an eval never writes into `root`.
#[derive(Clone)]
pub struct EvalCtx {
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub settings: Arc<Settings>,
    pub seed: u64,
    pub size: usize,
    /// A question set or recorded replies to use instead of the generated ones.
    pub set: Option<PathBuf>,
    /// The label the report prints its figures under.
    pub source: String,
    pub padded: bool,
    /// The decision asker under test; none runs the keyword fallback.
    pub asker: Option<Arc<Asker>>,
}
