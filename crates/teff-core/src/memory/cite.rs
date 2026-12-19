//! The snapshot of the symbols a memory cites, kept in the memory store.

use teff_store::Db;

// [SOT:mem:cited-symbols] Copies file, name and qualified name of each cited symbol from the code store into `cited_symbols`.
pub fn record(mem: &Db, code: &Db, symbol_ids: &[String]) -> teff_store::Result<()> {
    let _ = (mem, code, symbol_ids);
    unimplemented!("54-03: cited symbols")
}
