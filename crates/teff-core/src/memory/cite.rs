//! The snapshot of the symbols a memory cites, kept in the memory store.

use rusqlite::OptionalExtension;
use teff_store::Db;

// [SOT:mem:cited-symbols] Copies file, name and qualified name of each cited symbol from the code store into `cited_symbols`.
pub fn record(mem: &Db, code: &Db, symbol_ids: &[String]) -> teff_store::Result<()> {
    if symbol_ids.is_empty() {
        return Ok(());
    }
    let code_path = code.path().to_string_lossy().into_owned();
    let rows = mem.read(|c| {
        c.execute("ATTACH DATABASE ?1 AS code", [code_path.as_str()])?;
        let mut out = Vec::new();
        for id in symbol_ids {
            let row: Option<(String, String, String, String)> = c
                .query_row(
                    "SELECT id, file, name, qualified FROM code.symbols WHERE id = ?1",
                    [id.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if let Some(row) = row {
                out.push(row);
            }
        }
        Ok(out)
    })?;
    mem.write(move |tx| {
        for (id, file, name, qualified) in &rows {
            tx.execute(
                "INSERT INTO cited_symbols (symbol_id, file, name, qualified)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(symbol_id) DO UPDATE SET file = excluded.file,
                   name = excluded.name, qualified = excluded.qualified",
                rusqlite::params![id, file, name, qualified],
            )?;
        }
        Ok(())
    })
}
