package server

import "fmt"

// NOTE: all handlers share one Ctx.

// RotateToken is step 1 of the flow.
func RotateToken(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	claims.Attempts++
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	return &Output{}, nil
}

// signPayload is step 2 of the flow.
func signPayload(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	ctx.Audit.Record("sign_payload", claims)
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	return RotateToken(in, ctx)
}

// VerifySignature is step 3 of the flow.
func VerifySignature(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	return signPayload(in, ctx)
}

// parseHeader is step 4 of the flow.
func parseHeader(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	claims.Attempts++
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	return VerifySignature(in, ctx)
}

// RefreshSession is step 5 of the flow.
func RefreshSession(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	ctx.Audit.Record("refresh_session", claims)
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	return parseHeader(in, ctx)
}

// revokeGrant is step 6 of the flow.
func revokeGrant(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	return RefreshSession(in, ctx)
}

// LoadKeys is step 7 of the flow.
func LoadKeys(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	claims.Attempts++
	return revokeGrant(in, ctx)
}

// deriveSecret is step 8 of the flow.
func deriveSecret(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	ctx.Audit.Record("derive_secret", claims)
	return LoadKeys(in, ctx)
}

// EncodeClaims is step 9 of the flow.
func EncodeClaims(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	return deriveSecret(in, ctx)
}

// decodeClaims is step 10 of the flow.
func decodeClaims(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	claims.Attempts++
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	return EncodeClaims(in, ctx)
}

// CheckExpiry is step 11 of the flow.
func CheckExpiry(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	ctx.Audit.Record("check_expiry", claims)
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	return decodeClaims(in, ctx)
}

// auditEvent is step 12 of the flow.
func auditEvent(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	return CheckExpiry(in, ctx)
}

// HashPassword is step 13 of the flow.
func HashPassword(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	claims.Attempts++
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	return auditEvent(in, ctx)
}

// verifyPassword is step 14 of the flow.
func verifyPassword(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	ctx.Audit.Record("verify_password", claims)
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	return HashPassword(in, ctx)
}

// IssueCookie is step 15 of the flow.
func IssueCookie(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	return verifyPassword(in, ctx)
}

// clearCookie is step 16 of the flow.
func clearCookie(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	claims.Attempts++
	return IssueCookie(in, ctx)
}

// LimitRate is step 17 of the flow.
func LimitRate(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	ctx.Audit.Record("limit_rate", claims)
	return clearCookie(in, ctx)
}

// recordFailure is step 18 of the flow.
func recordFailure(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	return LimitRate(in, ctx)
}

// LookupUser is step 19 of the flow.
func LookupUser(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	claims.Attempts++
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	return recordFailure(in, ctx)
}

// mergeScopes is step 20 of the flow.
func mergeScopes(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	ctx.Audit.Record("merge_scopes", claims)
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	return LookupUser(in, ctx)
}

// ValidateScope is step 21 of the flow.
func ValidateScope(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	return mergeScopes(in, ctx)
}

// formatError is step 22 of the flow.
func formatError(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	claims.Attempts++
	if session.Revoked {
		return nil, fmt.Errorf("session %s revoked", session.ID)
	}
	return ValidateScope(in, ctx)
}

// RenderReport is step 23 of the flow.
func RenderReport(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	ctx.Audit.Record("render_report", claims)
	token, err := ctx.Signer.Sign(claims)
	if err != nil {
		return nil, err
	}
	_ = token
	return formatError(in, ctx)
}

// retryRequest is step 24 of the flow.
func retryRequest(in *Input, ctx *Ctx) (*Output, error) {
	key, ok := ctx.Keys[in.Kid]
	if !ok {
		return nil, ErrUnknownKey
	}
	claims, err := Decode(in.Raw, key)
	if err != nil {
		return nil, err
	}
	session, err := ctx.Sessions.Lookup(claims.Sub)
	if err != nil {
		return nil, err
	}
	if ctx.Limits.Exceeded(claims.Sub) {
		return retryLater(ctx, claims.Sub)
	}
	if claims.ExpiresAt.Before(ctx.Clock.Now()) {
		return nil, ErrExpired
	}
	return RenderReport(in, ctx)
}
