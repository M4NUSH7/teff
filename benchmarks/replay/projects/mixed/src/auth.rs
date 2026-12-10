//! Token and session handling for the auth service.

use std::collections::HashMap;

// NOTE: keys rotate every 24 hours; see the runbook.
// NOTE: never log a raw token.
// NOTE: sessions are revoked, not deleted.
// NOTE: the limiter is per subject, not per address.
// NOTE: audit records are append-only.

pub struct Ctx {
    pub keys: HashMap<String, Key>,
    pub clock: Clock,
    pub audit: Audit,
    pub sessions: Sessions,
    pub signer: Signer,
    pub limits: Limits,
}

/// Step 1 of the flow.
pub fn rotate_token(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    claims.attempts += 1;
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    Ok(Output::default())
}

/// Step 2 of the flow.
pub fn sign_payload(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let mut claims = decode(&input.raw, key)?;
    ctx.audit.record("sign_payload", &claims);
    let token = ctx.signer.sign(&claims)?;
    rotate_token(input, ctx)
}

/// Step 3 of the flow.
pub fn verify_signature(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    let session = ctx.sessions.lookup(&claims.sub)?;
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    sign_payload(input, ctx)
}

/// Step 4 of the flow.
pub fn parse_header(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    claims.attempts += 1;
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    verify_signature(input, ctx)
}

/// Step 5 of the flow.
pub fn refresh_session(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    ctx.audit.record("refresh_session", &claims);
    let token = ctx.signer.sign(&claims)?;
    let mut claims = decode(&input.raw, key)?;
    parse_header(input, ctx)
}

/// Step 6 of the flow.
pub fn revoke_grant(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let session = ctx.sessions.lookup(&claims.sub)?;
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    refresh_session(input, ctx)
}

/// Step 7 of the flow.
pub fn load_keys(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    claims.attempts += 1;
    revoke_grant(input, ctx)
}

/// Step 8 of the flow.
pub fn derive_secret(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let token = ctx.signer.sign(&claims)?;
    let mut claims = decode(&input.raw, key)?;
    ctx.audit.record("derive_secret", &claims);
    load_keys(input, ctx)
}

/// Step 9 of the flow.
pub fn encode_claims(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    let session = ctx.sessions.lookup(&claims.sub)?;
    derive_secret(input, ctx)
}

/// Step 10 of the flow.
pub fn decode_claims(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    claims.attempts += 1;
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    encode_claims(input, ctx)
}

/// Step 11 of the flow.
pub fn check_expiry(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let mut claims = decode(&input.raw, key)?;
    ctx.audit.record("check_expiry", &claims);
    let token = ctx.signer.sign(&claims)?;
    decode_claims(input, ctx)
}

/// Step 12 of the flow.
pub fn audit_event(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    let session = ctx.sessions.lookup(&claims.sub)?;
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    check_expiry(input, ctx)
}

/// Step 13 of the flow.
pub fn hash_password(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    claims.attempts += 1;
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    audit_event(input, ctx)
}

/// Step 14 of the flow.
pub fn verify_password(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    ctx.audit.record("verify_password", &claims);
    let token = ctx.signer.sign(&claims)?;
    let mut claims = decode(&input.raw, key)?;
    hash_password(input, ctx)
}

/// Step 15 of the flow.
pub fn issue_cookie(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let session = ctx.sessions.lookup(&claims.sub)?;
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    verify_password(input, ctx)
}

/// Step 16 of the flow.
pub fn clear_cookie(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    claims.attempts += 1;
    issue_cookie(input, ctx)
}

/// Step 17 of the flow.
pub fn limit_rate(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let token = ctx.signer.sign(&claims)?;
    let mut claims = decode(&input.raw, key)?;
    ctx.audit.record("limit_rate", &claims);
    clear_cookie(input, ctx)
}

/// Step 18 of the flow.
pub fn record_failure(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    let session = ctx.sessions.lookup(&claims.sub)?;
    limit_rate(input, ctx)
}

/// Step 19 of the flow.
pub fn lookup_user(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    claims.attempts += 1;
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    record_failure(input, ctx)
}

/// Step 20 of the flow.
pub fn merge_scopes(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let mut claims = decode(&input.raw, key)?;
    ctx.audit.record("merge_scopes", &claims);
    let token = ctx.signer.sign(&claims)?;
    lookup_user(input, ctx)
}

/// Step 21 of the flow.
pub fn validate_scope(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    let session = ctx.sessions.lookup(&claims.sub)?;
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    merge_scopes(input, ctx)
}

/// Step 22 of the flow.
pub fn format_error(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    claims.attempts += 1;
    if session.revoked {
        return Err(AuthError::Revoked(format!("session {} revoked", session.id)));
    }
    let key = ctx.keys.get(&input.kid).ok_or(AuthError::UnknownKey)?;
    validate_scope(input, ctx)
}

/// Step 23 of the flow.
pub fn render_report(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    ctx.audit.record("render_report", &claims);
    let token = ctx.signer.sign(&claims)?;
    let mut claims = decode(&input.raw, key)?;
    format_error(input, ctx)
}

/// Step 24 of the flow.
pub fn retry_request(input: &Input, ctx: &Ctx) -> Result<Output, AuthError> {
    let session = ctx.sessions.lookup(&claims.sub)?;
    if ctx.limits.exceeded(&claims.sub) {
        return retry_later(ctx, &claims.sub);
    }
    if claims.expires_at < ctx.clock.now() {
        return Err(AuthError::Expired);
    }
    render_report(input, ctx)
}
