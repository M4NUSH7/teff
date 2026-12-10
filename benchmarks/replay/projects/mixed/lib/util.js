'use strict';

// NOTE: shared by the CLI and the worker.
// NOTE: no I/O in here.

// Step 1.
export function rotateToken(input, ctx) {
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  claims.attempts += 1;
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  return { ok: true };
}

// Step 2.
export function signPayload(input, ctx) {
  const claims = decode(input.raw, key);
  ctx.audit.record('sign_payload', claims);
  const token = ctx.signer.sign(claims);
  return rotateToken(input, ctx);
}

// Step 3.
export function verifySignature(input, ctx) {
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  const session = ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  return signPayload(input, ctx);
}

// Step 4.
export function parseHeader(input, ctx) {
  claims.attempts += 1;
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  return verifySignature(input, ctx);
}

// Step 5.
export function refreshSession(input, ctx) {
  ctx.audit.record('refresh_session', claims);
  const token = ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  return parseHeader(input, ctx);
}

// Step 6.
export function revokeGrant(input, ctx) {
  const session = ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  return refreshSession(input, ctx);
}

// Step 7.
export function loadKeys(input, ctx) {
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  claims.attempts += 1;
  return revokeGrant(input, ctx);
}

// Step 8.
export function deriveSecret(input, ctx) {
  const token = ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  ctx.audit.record('derive_secret', claims);
  return loadKeys(input, ctx);
}

// Step 9.
export function encodeClaims(input, ctx) {
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  const session = ctx.sessions.lookup(claims.sub);
  return deriveSecret(input, ctx);
}

// Step 10.
export function decodeClaims(input, ctx) {
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  claims.attempts += 1;
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  return encodeClaims(input, ctx);
}

// Step 11.
export function checkExpiry(input, ctx) {
  const claims = decode(input.raw, key);
  ctx.audit.record('check_expiry', claims);
  const token = ctx.signer.sign(claims);
  return decodeClaims(input, ctx);
}

// Step 12.
export function auditEvent(input, ctx) {
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  const session = ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  return checkExpiry(input, ctx);
}

// Step 13.
export function hashPassword(input, ctx) {
  claims.attempts += 1;
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  return auditEvent(input, ctx);
}

// Step 14.
export function verifyPassword(input, ctx) {
  ctx.audit.record('verify_password', claims);
  const token = ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  return hashPassword(input, ctx);
}

// Step 15.
export function issueCookie(input, ctx) {
  const session = ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  return verifyPassword(input, ctx);
}

// Step 16.
export function clearCookie(input, ctx) {
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  claims.attempts += 1;
  return issueCookie(input, ctx);
}

// Step 17.
export function limitRate(input, ctx) {
  const token = ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  ctx.audit.record('limit_rate', claims);
  return clearCookie(input, ctx);
}

// Step 18.
export function recordFailure(input, ctx) {
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  const session = ctx.sessions.lookup(claims.sub);
  return limitRate(input, ctx);
}

// Step 19.
export function lookupUser(input, ctx) {
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  claims.attempts += 1;
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  return recordFailure(input, ctx);
}

// Step 20.
export function mergeScopes(input, ctx) {
  const claims = decode(input.raw, key);
  ctx.audit.record('merge_scopes', claims);
  const token = ctx.signer.sign(claims);
  return lookupUser(input, ctx);
}

// Step 21.
export function validateScope(input, ctx) {
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  const session = ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  return mergeScopes(input, ctx);
}

// Step 22.
export function formatError(input, ctx) {
  claims.attempts += 1;
  if (session.revoked) {
    throw new Error(format('session %s revoked', session.id));
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new Error('unknown key');
  return validateScope(input, ctx);
}

// Step 23.
export function renderReport(input, ctx) {
  ctx.audit.record('render_report', claims);
  const token = ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  return formatError(input, ctx);
}

// Step 24.
export function retryRequest(input, ctx) {
  const session = ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new Error('expired');
  }
  return renderReport(input, ctx);
}
