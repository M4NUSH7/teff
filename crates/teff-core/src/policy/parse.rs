//! Shell command parser for PowerShell and POSIX sh (plan 27.2).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    PowerShell,
    Posix,
}

impl ShellKind {
    pub fn native() -> Self {
        if cfg!(windows) {
            ShellKind::PowerShell
        } else {
            ShellKind::Posix
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unparseable;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub raw: String,
    pub program: String,
    pub args: Vec<String>,
    pub redir_writes: Vec<String>,
    pub unknown: bool,
}

pub fn parse(command: &str, shell: ShellKind) -> Result<Vec<Segment>, Unparseable> {
    let parts = split_segments(command, shell)?;
    if parts.is_empty() {
        return Err(Unparseable);
    }
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        out.push(analyse(&part, shell)?);
    }
    Ok(out)
}

fn split_segments(command: &str, shell: ShellKind) -> Result<Vec<String>, Unparseable> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    let bytes = command.as_bytes();
    while i < bytes.len() {
        if let Some((len, word, unknown)) = read_here_string(command, i, shell)? {
            cur.push_str(&word);
            if unknown {
                // kept on the segment later via analyse
            }
            i += len;
            continue;
        }
        if in_operator(command, i, shell) {
            if !cur.trim().is_empty() {
                segs.push(cur);
                cur = String::new();
            } else {
                cur.clear();
            }
            i += op_len(command, i);
            continue;
        }
        let c = command[i..].chars().next().unwrap();
        match c {
            '\'' if shell == ShellKind::Posix || !in_double(command, i) => {
                let (n, piece) = read_single(command, i)?;
                cur.push_str(&piece);
                i += n;
            }
            '"' => {
                let (n, piece, _) = read_double(command, i, shell)?;
                cur.push_str(&piece);
                i += n;
            }
            '`' if shell == ShellKind::Posix => {
                let (n, piece) = read_backtick_subst(command, i)?;
                cur.push_str(&piece);
                i += n;
            }
            '`' if shell == ShellKind::PowerShell => {
                let rest = &command[i..];
                let mut ch = rest.chars();
                ch.next();
                if let Some(n) = ch.next() {
                    cur.push(n);
                    i += 1 + n.len_utf8();
                } else {
                    return Err(Unparseable);
                }
            }
            '\\' if shell == ShellKind::Posix => {
                let rest = &command[i..];
                let mut ch = rest.chars();
                ch.next();
                match ch.next() {
                    Some('\n') => i += 1 + '\n'.len_utf8(),
                    Some(n) => {
                        cur.push(n);
                        i += 1 + n.len_utf8();
                    }
                    None => return Err(Unparseable),
                }
            }
            '$' if command[i..].starts_with("$(") => {
                let (n, piece) = read_dollar_subst(command, i)?;
                cur.push_str(&piece);
                i += n;
            }
            '&' if shell == ShellKind::PowerShell && script_block_at(command, i) => {
                let (n, piece) = read_script_block(command, i)?;
                cur.push_str(&piece);
                i += n;
            }
            _ => {
                cur.push(c);
                i += c.len_utf8();
            }
        }
    }
    if !cur.trim().is_empty() {
        segs.push(cur);
    }
    Ok(segs)
}

fn in_double(_command: &str, _i: usize) -> bool {
    false
}

fn in_operator(command: &str, i: usize, shell: ShellKind) -> bool {
    let rest = &command[i..];
    if rest.starts_with("&&") || rest.starts_with("||") {
        return true;
    }
    if rest.starts_with('\n') || rest.starts_with("\r\n") {
        return true;
    }
    if rest.starts_with(';') || rest.starts_with('|') {
        return true;
    }
    if rest.starts_with('&') {
        if i > 0 && command.as_bytes()[i - 1] == b'>' {
            return false;
        }
        if rest.starts_with("&>") {
            return false;
        }
        if shell == ShellKind::PowerShell && script_block_at(command, i) {
            return false;
        }
        return true;
    }
    false
}

fn op_len(command: &str, i: usize) -> usize {
    let rest = &command[i..];
    if rest.starts_with("&&") || rest.starts_with("||") || rest.starts_with("\r\n") {
        2
    } else {
        rest.chars().next().map(char::len_utf8).unwrap_or(1)
    }
}

fn script_block_at(command: &str, i: usize) -> bool {
    let rest = command[i..].trim_start_matches('&').trim_start();
    rest.starts_with('{')
}

fn read_single(command: &str, i: usize) -> Result<(usize, String), Unparseable> {
    let rest = &command[i..];
    let mut chars = rest.chars();
    chars.next();
    let mut out = String::from("'");
    let mut n = 1;
    for c in chars {
        out.push(c);
        n += c.len_utf8();
        if c == '\'' {
            return Ok((n, out));
        }
    }
    Err(Unparseable)
}

fn read_double(command: &str, i: usize, shell: ShellKind) -> Result<(usize, String, bool), Unparseable> {
    let mut out = String::from("\"");
    let mut n = 1;
    let mut unknown = false;
    let mut pos = i + 1;
    while pos < command.len() {
        if command[pos..].starts_with("$(") {
            unknown = true;
            let (k, piece) = read_dollar_subst(command, pos)?;
            out.push_str(&piece);
            pos += k;
            n += k;
            continue;
        }
        if shell == ShellKind::Posix && command[pos..].starts_with('`') {
            unknown = true;
            let (k, piece) = read_backtick_subst(command, pos)?;
            out.push_str(&piece);
            pos += k;
            n += k;
            continue;
        }
        let c = command[pos..].chars().next().unwrap();
        if shell == ShellKind::Posix && c == '\\' {
            out.push(c);
            pos += 1;
            n += 1;
            if let Some(n2) = command[pos..].chars().next() {
                out.push(n2);
                pos += n2.len_utf8();
                n += n2.len_utf8();
            }
            continue;
        }
        if shell == ShellKind::PowerShell && c == '`' {
            out.push(c);
            pos += 1;
            n += 1;
            if let Some(n2) = command[pos..].chars().next() {
                out.push(n2);
                pos += n2.len_utf8();
                n += n2.len_utf8();
            }
            continue;
        }
        out.push(c);
        pos += c.len_utf8();
        n += c.len_utf8();
        if c == '"' {
            return Ok((n, out, unknown));
        }
    }
    Err(Unparseable)
}

fn read_dollar_subst(command: &str, i: usize) -> Result<(usize, String), Unparseable> {
    let mut depth = 0;
    let mut n = 0;
    let mut out = String::new();
    let mut pos = i;
    while pos < command.len() {
        let c = command[pos..].chars().next().unwrap();
        out.push(c);
        n += c.len_utf8();
        pos += c.len_utf8();
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth == 0 {
                return Ok((n, out));
            }
        }
    }
    Err(Unparseable)
}

fn read_backtick_subst(command: &str, i: usize) -> Result<(usize, String), Unparseable> {
    let mut out = String::from("`");
    let mut n = 1;
    for c in command[i + 1..].chars() {
        out.push(c);
        n += c.len_utf8();
        if c == '`' {
            return Ok((n, out));
        }
    }
    Err(Unparseable)
}

fn read_script_block(command: &str, i: usize) -> Result<(usize, String), Unparseable> {
    let mut depth = 0;
    let mut n = 0;
    let mut out = String::new();
    let mut started = false;
    let mut pos = i;
    while pos < command.len() {
        let c = command[pos..].chars().next().unwrap();
        out.push(c);
        n += c.len_utf8();
        pos += c.len_utf8();
        if c == '{' {
            depth += 1;
            started = true;
        } else if c == '}' {
            depth -= 1;
            if started && depth == 0 {
                return Ok((n, out));
            }
        }
    }
    Err(Unparseable)
}

fn read_here_string(command: &str, i: usize, shell: ShellKind) -> Result<Option<(usize, String, bool)>, Unparseable> {
    if shell != ShellKind::PowerShell {
        return Ok(None);
    }
    let rest = &command[i..];
    let quote = if rest.starts_with("@'") {
        '\''
    } else if rest.starts_with("@\"") {
        '"'
    } else {
        return Ok(None);
    };
    let closer = format!("\n{quote}@");
    let cr_closer = format!("\r\n{quote}@");
    let search = &command[i + 2..];
    let pos = search
        .find(&closer)
        .map(|p| (p, closer.len()))
        .or_else(|| search.find(&cr_closer).map(|p| (p, cr_closer.len())));
    let Some((p, clen)) = pos else {
        return Err(Unparseable);
    };
    let n = 2 + p + clen;
    Ok(Some((n, command[i..i + n].to_string(), false)))
}

fn analyse(part: &str, shell: ShellKind) -> Result<Segment, Unparseable> {
    let unknown = has_unknown(part, shell);
    let (words, redir_writes) = words_and_redirs(part, shell)?;
    let mut words = words;
    strip_prefixes(&mut words, shell);
    if words.is_empty() {
        return Ok(Segment {
            raw: part.trim().to_string(),
            program: String::new(),
            args: Vec::new(),
            redir_writes,
            unknown: true,
        });
    }
    let program = program_name(&words[0], shell);
    let args = words[1..].to_vec();
    Ok(Segment {
        raw: part.trim().to_string(),
        program,
        args,
        redir_writes,
        unknown,
    })
}

fn has_unknown(part: &str, shell: ShellKind) -> bool {
    part.contains("$(")
        || (shell == ShellKind::Posix && part.contains('`'))
        || (shell == ShellKind::PowerShell && (part.contains("& {") || part.contains("&{")))
}

fn words_and_redirs(part: &str, shell: ShellKind) -> Result<(Vec<String>, Vec<String>), Unparseable> {
    let tokens = tokenize_words(part, shell)?;
    let mut words = Vec::new();
    let mut redirs = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        if is_fd_dup(t) {
            i += 1;
            continue;
        }
        if let Some(path) = redir_path(t) {
            if !path.is_empty() {
                redirs.push(unquote(&path, shell));
                i += 1;
                continue;
            }
            if i + 1 < tokens.len() {
                redirs.push(unquote(&tokens[i + 1], shell));
                i += 2;
                continue;
            }
            return Err(Unparseable);
        }
        words.push(unquote(t, shell));
        i += 1;
    }
    Ok((words, redirs))
}

fn tokenize_words(part: &str, shell: ShellKind) -> Result<Vec<String>, Unparseable> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    let push = |words: &mut Vec<String>, cur: &mut String| {
        if !cur.is_empty() {
            words.push(std::mem::take(cur));
        }
    };
    while i < part.len() {
        let c = part[i..].chars().next().unwrap();
        if c == ' ' || c == '\t' {
            push(&mut words, &mut cur);
            i += 1;
            continue;
        }
        if c == '\'' {
            let (n, piece) = read_single(part, i)?;
            cur.push_str(&piece);
            i += n;
            continue;
        }
        if c == '"' {
            let (n, piece, _) = read_double(part, i, shell)?;
            cur.push_str(&piece);
            i += n;
            continue;
        }
        if part[i..].starts_with("$(") {
            let (n, piece) = read_dollar_subst(part, i)?;
            cur.push_str(&piece);
            i += n;
            continue;
        }
        cur.push(c);
        i += c.len_utf8();
    }
    push(&mut words, &mut cur);
    Ok(words)
}

fn is_fd_dup(t: &str) -> bool {
    t == "2>&1" || t == "1>&2" || t == ">&2" || t == "&>" || t.ends_with(">&1") && t.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn redir_path(t: &str) -> Option<String> {
    let t = t.trim();
    if t == "2>&1" || t == "1>&2" {
        return None;
    }
    for prefix in [ ">>", ">", "1>>", "1>", "2>>", "2>" ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            if rest.starts_with('&') {
                return None;
            }
            return Some(rest.to_string());
        }
    }
    None
}

fn unquote(t: &str, shell: ShellKind) -> String {
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return t[1..t.len() - 1].to_string();
    }
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        return unescape(inner, shell);
    }
    unescape(t, shell)
}

fn unescape(s: &str, shell: ShellKind) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if shell == ShellKind::Posix && c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
            continue;
        }
        if shell == ShellKind::PowerShell && c == '`' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn strip_prefixes(words: &mut Vec<String>, shell: ShellKind) {
    loop {
        if words.is_empty() {
            return;
        }
        let w = words[0].as_str();
        let lower = w.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "sudo" | "env" | "command" | "time" | "nohup"
        ) {
            words.remove(0);
            while !words.is_empty() && words[0].starts_with('-') {
                let opt = words.remove(0);
                if takes_value(&opt) && !opt.contains('=') && !words.is_empty() {
                    words.remove(0);
                }
            }
            continue;
        }
        if shell == ShellKind::PowerShell && w == "&" {
            words.remove(0);
            continue;
        }
        if is_assignment(w) {
            words.remove(0);
            continue;
        }
        return;
    }
}

fn takes_value(opt: &str) -> bool {
    matches!(opt, "-u" | "-C" | "-c" | "--user" | "-i")
}

fn is_assignment(w: &str) -> bool {
    let Some((name, _)) = w.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn program_name(word: &str, shell: ShellKind) -> String {
    let path = std::path::Path::new(word);
    let base = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| word.to_string());
    let mut name = base;
    for ext in [".exe", ".cmd", ".bat", ".EXE", ".CMD", ".BAT"] {
        if let Some(stem) = name.strip_suffix(ext) {
            name = stem.to_string();
            break;
        }
    }
    if shell == ShellKind::PowerShell || cfg!(windows) {
        name.make_ascii_lowercase();
    }
    if shell == ShellKind::PowerShell {
        match name.as_str() {
            "rm" | "del" | "erase" | "ri" | "rd" | "rmdir" => name = "remove-item".into(),
            "cp" | "copy" => name = "copy-item".into(),
            "mv" | "move" => name = "move-item".into(),
            "iwr" => name = "invoke-webrequest".into(),
            "irm" => name = "invoke-restmethod".into(),
            "iex" => name = "invoke-expression".into(),
            "gci" | "ls" | "dir" => name = "get-childitem".into(),
            "gc" | "cat" | "type" => name = "get-content".into(),
            _ => {}
        }
    }
    name
}

pub fn split_hook_args(run: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut chars = run.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            '\'' => {
                for n in chars.by_ref() {
                    if n == '\'' {
                        break;
                    }
                    cur.push(n);
                }
            }
            '"' => {
                for n in chars.by_ref() {
                    if n == '"' {
                        break;
                    }
                    cur.push(n);
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}
