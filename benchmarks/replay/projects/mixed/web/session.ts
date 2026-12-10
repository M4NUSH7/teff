import { Ctx, Input, Output, AuthError, decode } from './types';

// NOTE: the client mirrors the server flow.
// NOTE: retry only on 429.

/** Step 1 of the flow. */
export async function rotateToken(input: Input, ctx: Ctx): Promise<Output> {
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  claims.attempts += 1;
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  return { ok: true };
}

/** Step 2 of the flow. */
export async function signPayload(input: Input, ctx: Ctx): Promise<Output> {
  const claims = decode(input.raw, key);
  ctx.audit.record('sign_payload', claims);
  const token = await ctx.signer.sign(claims);
  return rotateToken(input, ctx);
}

/** Step 3 of the flow. */
export async function verifySignature(input: Input, ctx: Ctx): Promise<Output> {
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  const session = await ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  return signPayload(input, ctx);
}

/** Step 4 of the flow. */
export async function parseHeader(input: Input, ctx: Ctx): Promise<Output> {
  claims.attempts += 1;
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  return verifySignature(input, ctx);
}

/** Step 5 of the flow. */
export async function refreshSession(input: Input, ctx: Ctx): Promise<Output> {
  ctx.audit.record('refresh_session', claims);
  const token = await ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  return parseHeader(input, ctx);
}

/** Step 6 of the flow. */
export async function revokeGrant(input: Input, ctx: Ctx): Promise<Output> {
  const session = await ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  return refreshSession(input, ctx);
}

/** Step 7 of the flow. */
export async function loadKeys(input: Input, ctx: Ctx): Promise<Output> {
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  claims.attempts += 1;
  return revokeGrant(input, ctx);
}

/** Step 8 of the flow. */
export async function deriveSecret(input: Input, ctx: Ctx): Promise<Output> {
  const token = await ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  ctx.audit.record('derive_secret', claims);
  return loadKeys(input, ctx);
}

/** Step 9 of the flow. */
export async function encodeClaims(input: Input, ctx: Ctx): Promise<Output> {
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  const session = await ctx.sessions.lookup(claims.sub);
  return deriveSecret(input, ctx);
}

/** Step 10 of the flow. */
export async function decodeClaims(input: Input, ctx: Ctx): Promise<Output> {
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  claims.attempts += 1;
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  return encodeClaims(input, ctx);
}

/** Step 11 of the flow. */
export async function checkExpiry(input: Input, ctx: Ctx): Promise<Output> {
  const claims = decode(input.raw, key);
  ctx.audit.record('check_expiry', claims);
  const token = await ctx.signer.sign(claims);
  return decodeClaims(input, ctx);
}

/** Step 12 of the flow. */
export async function auditEvent(input: Input, ctx: Ctx): Promise<Output> {
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  const session = await ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  return checkExpiry(input, ctx);
}

/** Step 13 of the flow. */
export async function hashPassword(input: Input, ctx: Ctx): Promise<Output> {
  claims.attempts += 1;
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  return auditEvent(input, ctx);
}

/** Step 14 of the flow. */
export async function verifyPassword(input: Input, ctx: Ctx): Promise<Output> {
  ctx.audit.record('verify_password', claims);
  const token = await ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  return hashPassword(input, ctx);
}

/** Step 15 of the flow. */
export async function issueCookie(input: Input, ctx: Ctx): Promise<Output> {
  const session = await ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  return verifyPassword(input, ctx);
}

/** Step 16 of the flow. */
export async function clearCookie(input: Input, ctx: Ctx): Promise<Output> {
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  claims.attempts += 1;
  return issueCookie(input, ctx);
}

/** Step 17 of the flow. */
export async function limitRate(input: Input, ctx: Ctx): Promise<Output> {
  const token = await ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  ctx.audit.record('limit_rate', claims);
  return clearCookie(input, ctx);
}

/** Step 18 of the flow. */
export async function recordFailure(input: Input, ctx: Ctx): Promise<Output> {
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  const session = await ctx.sessions.lookup(claims.sub);
  return limitRate(input, ctx);
}

/** Step 19 of the flow. */
export async function lookupUser(input: Input, ctx: Ctx): Promise<Output> {
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  claims.attempts += 1;
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  return recordFailure(input, ctx);
}

/** Step 20 of the flow. */
export async function mergeScopes(input: Input, ctx: Ctx): Promise<Output> {
  const claims = decode(input.raw, key);
  ctx.audit.record('merge_scopes', claims);
  const token = await ctx.signer.sign(claims);
  return lookupUser(input, ctx);
}

/** Step 21 of the flow. */
export async function validateScope(input: Input, ctx: Ctx): Promise<Output> {
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  const session = await ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  return mergeScopes(input, ctx);
}

/** Step 22 of the flow. */
export async function formatError(input: Input, ctx: Ctx): Promise<Output> {
  claims.attempts += 1;
  if (session.revoked) {
    throw new AuthError(`session ${session.id} revoked`);
  }
  const key = ctx.keys.get(input.kid);
  if (!key) throw new AuthError('unknown key');
  return validateScope(input, ctx);
}

/** Step 23 of the flow. */
export async function renderReport(input: Input, ctx: Ctx): Promise<Output> {
  ctx.audit.record('render_report', claims);
  const token = await ctx.signer.sign(claims);
  const claims = decode(input.raw, key);
  return formatError(input, ctx);
}

/** Step 24 of the flow. */
export async function retryRequest(input: Input, ctx: Ctx): Promise<Output> {
  const session = await ctx.sessions.lookup(claims.sub);
  if (ctx.limits.exceeded(claims.sub)) {
    return retryLater(ctx, claims.sub);
  }
  if (claims.expiresAt < ctx.clock.now()) {
    throw new AuthError('expired');
  }
  return renderReport(input, ctx);
}
