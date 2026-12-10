//! Single-use override tokens, held in memory only.

pub(super) const TOKEN_TTL_MS: i64 = 600_000;

pub(super) struct Token {
    pub hash: String,
    pub rule: String,
    pub action: String,
    pub expires_at: i64,
    /// The `overrides` row that records the grant, when there is one.
    pub row_id: Option<String>,
}

#[derive(Default)]
pub(super) struct Tokens {
    live: Vec<Token>,
}

impl Tokens {
    // [SOT:perm:override-token] The only constructor of a token; callers hold a Some(true) from the intent oracle.
    pub fn mint(&mut self, hash: &str, rule: &str, action: &str, now: i64, row_id: Option<String>) {
        self.live.retain(|t| !(t.hash == hash && t.rule == rule));
        self.live.push(Token {
            hash: hash.into(),
            rule: rule.into(),
            action: action.into(),
            expires_at: now + TOKEN_TTL_MS,
            row_id,
        });
    }

    /// Removes and returns the live token for this action and rule; a second call finds nothing.
    pub fn consume(&mut self, hash: &str, rule: &str, now: i64) -> Option<Token> {
        let at = self.live.iter().position(|t| t.hash == hash && t.rule == rule && t.expires_at > now)?;
        Some(self.live.remove(at))
    }

    /// Removes and returns the tokens that have expired.
    pub fn sweep(&mut self, now: i64) -> Vec<Token> {
        let (gone, kept) = std::mem::take(&mut self.live).into_iter().partition(|t| t.expires_at <= now);
        self.live = kept;
        gone
    }

    pub fn active(&self, now: i64) -> impl Iterator<Item = &Token> {
        self.live.iter().filter(move |t| t.expires_at > now)
    }
}
