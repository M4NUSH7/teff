//! Origin URL parsing for provider and repository defaults.

pub fn provider(origin: &str) -> &'static str {
    match parts(origin)
        .map(|(host, _)| host.to_ascii_lowercase())
        .as_deref()
    {
        Some("github.com") => "github",
        Some("gitlab.com") => "gitlab",
        Some("bitbucket.org") => "bitbucket",
        _ => "none",
    }
}

pub fn slug(origin: &str) -> Option<String> {
    parts(origin).map(|(_, path)| path.to_string())
}

pub fn url(origin: &str) -> Option<String> {
    let (host, path) = parts(origin)?;
    Some(format!("https://{host}/{path}"))
}

fn parts(origin: &str) -> Option<(&str, &str)> {
    let origin = origin.trim();
    let (host, path) = if let Some((_, rest)) = origin.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?.split(':').next()?;
        (host, path)
    } else {
        let (authority, path) = origin.split_once(':')?;
        (authority.rsplit('@').next()?, path)
    };
    let path = path.split(['?', '#']).next()?.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() || !path.contains('/') {
        return None;
    }
    Some((host, path))
}
