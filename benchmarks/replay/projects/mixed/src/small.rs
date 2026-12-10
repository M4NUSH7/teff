//! Token and session handling for the auth service.

use std::collections::HashMap;

// NOTE: trimmed copy for the short-file case.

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
