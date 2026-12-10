use std::io;
use std::path::Path;

use teff_gate::plan::DecisionDraft;

use super::templates::{Templates, Vars};
use super::{inside, next_number, slug, write};

// [SOT:wf:adr] Draft proposed decisions after the highest existing ADR number.
pub(super) fn drafts(root: &Path, dir: &Path, decisions: &[DecisionDraft]) -> io::Result<()> {
    if decisions.is_empty() {
        return Ok(());
    }
    let first = next_number(&inside(root, dir)?)?;
    let templates = Templates::new(root);
    for (offset, decision) in decisions.iter().enumerate() {
        let number = first
            .checked_add(offset as u32)
            .ok_or_else(|| super::invalid("ADR numbering exhausted"))?;
        let mut vars = Vars::project(root);
        vars.set("cfg.adr.number", format!("{number:04}"));
        vars.set("cfg.adr.title", &decision.title);
        vars.set("cfg.adr.context", &decision.context);
        vars.set("cfg.adr.decision", &decision.decision);
        vars.set("cfg.adr.consequences", &decision.consequences);
        let text = templates.render("adr", &vars)?;
        write(
            root,
            &dir.join(format!("{number:04}-{}.md", slug(&decision.title))),
            &text,
        )?;
    }
    Ok(())
}
