use super::{Captures, StructError, captures::multi_text, pattern::metavar_at};

// [SOT:structural:expand] Expand captures while retaining the original separators of sibling sequences.
pub fn expand(template: &str, caps: &Captures<'_>) -> Result<String, StructError> {
    let mut output = String::new();
    let mut offset = 0;
    for _ in 0..template.len() {
        if offset >= template.len() {
            break;
        }
        if template[offset..].starts_with("$$$") {
            if let Some((end, meta)) = metavar_at(template, offset) {
                let value = caps
                    .multi(&meta.name)
                    .ok_or_else(|| StructError::UnknownMetavar(meta.name.clone()))?;
                output.push_str(multi_text(value));
                offset = end;
                continue;
            }
        } else if template[offset..].starts_with("$$") {
            output.push('$');
            offset += 2;
            continue;
        } else if let Some((end, meta)) = metavar_at(template, offset) {
            let value = caps
                .single(&meta.name)
                .ok_or_else(|| StructError::UnknownMetavar(meta.name.clone()))?;
            output.push_str(value.node.text());
            offset = end;
            continue;
        }
        let ch = template[offset..].chars().next().expect("nonempty suffix");
        output.push(ch);
        offset += ch.len_utf8();
    }
    Ok(output)
}
