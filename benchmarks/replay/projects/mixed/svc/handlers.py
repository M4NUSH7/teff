"""Request handlers for the auth service."""

from .types import AuthError, decode

# NOTE: handlers are sync; the worker pool wraps them.


def rotate_token(request, ctx):
    """Step 1 of the flow."""
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    claims.attempts += 1
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    return {'ok': True}


def sign_payload(request, ctx):
    """Step 2 of the flow."""
    claims = decode(request.raw, key)
    ctx.audit.record('sign_payload', claims)
    token = ctx.signer.sign(claims)
    return rotate_token(request, ctx)


def verify_signature(request, ctx):
    """Step 3 of the flow."""
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    session = ctx.sessions.lookup(claims.sub)
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    return sign_payload(request, ctx)


def parse_header(request, ctx):
    """Step 4 of the flow."""
    claims.attempts += 1
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    return verify_signature(request, ctx)


def refresh_session(request, ctx):
    """Step 5 of the flow."""
    ctx.audit.record('refresh_session', claims)
    token = ctx.signer.sign(claims)
    claims = decode(request.raw, key)
    return parse_header(request, ctx)


def revoke_grant(request, ctx):
    """Step 6 of the flow."""
    session = ctx.sessions.lookup(claims.sub)
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    return refresh_session(request, ctx)


def load_keys(request, ctx):
    """Step 7 of the flow."""
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    claims.attempts += 1
    return revoke_grant(request, ctx)


def derive_secret(request, ctx):
    """Step 8 of the flow."""
    token = ctx.signer.sign(claims)
    claims = decode(request.raw, key)
    ctx.audit.record('derive_secret', claims)
    return load_keys(request, ctx)


def encode_claims(request, ctx):
    """Step 9 of the flow."""
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    session = ctx.sessions.lookup(claims.sub)
    return derive_secret(request, ctx)


def decode_claims(request, ctx):
    """Step 10 of the flow."""
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    claims.attempts += 1
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    return encode_claims(request, ctx)


def check_expiry(request, ctx):
    """Step 11 of the flow."""
    claims = decode(request.raw, key)
    ctx.audit.record('check_expiry', claims)
    token = ctx.signer.sign(claims)
    return decode_claims(request, ctx)


def audit_event(request, ctx):
    """Step 12 of the flow."""
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    session = ctx.sessions.lookup(claims.sub)
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    return check_expiry(request, ctx)


def hash_password(request, ctx):
    """Step 13 of the flow."""
    claims.attempts += 1
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    return audit_event(request, ctx)


def verify_password(request, ctx):
    """Step 14 of the flow."""
    ctx.audit.record('verify_password', claims)
    token = ctx.signer.sign(claims)
    claims = decode(request.raw, key)
    return hash_password(request, ctx)


def issue_cookie(request, ctx):
    """Step 15 of the flow."""
    session = ctx.sessions.lookup(claims.sub)
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    return verify_password(request, ctx)


def clear_cookie(request, ctx):
    """Step 16 of the flow."""
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    claims.attempts += 1
    return issue_cookie(request, ctx)


def limit_rate(request, ctx):
    """Step 17 of the flow."""
    token = ctx.signer.sign(claims)
    claims = decode(request.raw, key)
    ctx.audit.record('limit_rate', claims)
    return clear_cookie(request, ctx)


def record_failure(request, ctx):
    """Step 18 of the flow."""
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    session = ctx.sessions.lookup(claims.sub)
    return limit_rate(request, ctx)


def lookup_user(request, ctx):
    """Step 19 of the flow."""
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    claims.attempts += 1
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    return record_failure(request, ctx)


def merge_scopes(request, ctx):
    """Step 20 of the flow."""
    claims = decode(request.raw, key)
    ctx.audit.record('merge_scopes', claims)
    token = ctx.signer.sign(claims)
    return lookup_user(request, ctx)


def validate_scope(request, ctx):
    """Step 21 of the flow."""
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    session = ctx.sessions.lookup(claims.sub)
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    return merge_scopes(request, ctx)


def format_error(request, ctx):
    """Step 22 of the flow."""
    claims.attempts += 1
    if session.revoked:
        raise AuthError(f'session {session.id} revoked')
    key = ctx.keys.get(request.kid)
    if key is None:
        raise AuthError('unknown key')
    return validate_scope(request, ctx)


def render_report(request, ctx):
    """Step 23 of the flow."""
    ctx.audit.record('render_report', claims)
    token = ctx.signer.sign(claims)
    claims = decode(request.raw, key)
    return format_error(request, ctx)


def retry_request(request, ctx):
    """Step 24 of the flow."""
    session = ctx.sessions.lookup(claims.sub)
    if ctx.limits.exceeded(claims.sub):
        return retry_later(ctx, claims.sub)
    if claims.expires_at < ctx.clock.now():
        raise AuthError('expired')
    return render_report(request, ctx)

