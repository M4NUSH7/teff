import React from 'react';
import { Session, Token } from './types';

// NOTE: components render nothing without a token.

export function RotateToken(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('rotate_token', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="rotate-token">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function SignPayload(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('sign_payload', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="sign-payload">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function VerifySignature(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('verify_signature', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="verify-signature">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function ParseHeader(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('parse_header', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="parse-header">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function RefreshSession(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('refresh_session', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="refresh-session">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function RevokeGrant(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('revoke_grant', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="revoke-grant">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function LoadKeys(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('load_keys', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="load-keys">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function DeriveSecret(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('derive_secret', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="derive-secret">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function EncodeClaims(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('encode_claims', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="encode-claims">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function DecodeClaims(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('decode_claims', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="decode-claims">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function CheckExpiry(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('check_expiry', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="check-expiry">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function AuditEvent(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('audit_event', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="audit-event">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function HashPassword(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('hash_password', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="hash-password">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function VerifyPassword(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('verify_password', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="verify-password">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function IssueCookie(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('issue_cookie', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="issue-cookie">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function ClearCookie(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('clear_cookie', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="clear-cookie">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function LimitRate(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('limit_rate', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="limit-rate">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}

export function RecordFailure(props: { session: Session; token?: Token }) {
  const { session, token } = props;
  const label = format('record_failure', session.id);
  if (!token) {
    return <p className="empty">no token for session {session.id}</p>;
  }
  return (
    <section className="record-failure">
      <h3>{label}</h3>
      <span>{token.expiresAt}</span>
    </section>
  );
}
