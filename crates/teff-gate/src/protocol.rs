//! Judge card and answer types, and the rules that decode calibrated probabilities.

// [SOT:judge:protocol] Card and answer types (S3).

/// The most questions one card carries (plan section 8.3, rule 7).
pub const MAX_QUESTIONS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Choice,
    Score,
    Noul,
}

impl Kind {
    /// The type name, as stored and shown in prompts.
    pub fn type_name(self) -> &'static str {
        match self {
            Kind::Choice => "choice",
            Kind::Score => "score",
            Kind::Noul => "noul",
        }
    }
}

/// A typed question. `options` per kind:
/// - `Choice`: the option texts, used verbatim (the caller writes `label: description`).
/// - `Score`: one description per level, rendered as `level i: description`.
/// - `Noul`: empty, or `[if_false, if_true]` descriptions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub kind: Kind,
    pub text: String,
    pub options: Vec<String>,
}

/// The text being judged. The caller keeps it within 800 tokens (plan 8.3 rule 7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoded {
    /// Index of the chosen option.
    Choice(usize),
    /// The decoded level, `0..n`.
    Score(usize),
    Noul(bool),
    /// The answer is malformed or insufficiently confident.
    Unknown,
}

/// The answer to one question.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// Calibrated. `Noul`: one value, P(true). `Choice` and `Score`: one value per option.
    pub probabilities: Vec<f32>,
    pub decoded: Decoded,
    /// The tier that produced the probabilities.
    pub checkpoint: String,
    /// True when the answer came from a cache and no judge ran.
    pub cached: bool,
}

/// What is cached for a question: the probabilities and the tier that made them. The decoded
/// answer is derived on every hit, so the abstain band comes from the current config.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedAnswer {
    pub probabilities: Vec<f32>,
    pub checkpoint: String,
}

/// Confidence and validation limits for calibrated answers.
pub struct DecodeRules {
    pub min_top: f32,
    pub min_margin: f32,
    pub max_entropy: f32,
    pub sum_tolerance: f32,
}

impl Default for DecodeRules {
    fn default() -> Self {
        Self {
            min_top: 0.5,
            min_margin: 0.15,
            max_entropy: 0.9,
            sum_tolerance: 0.02,
        }
    }
}

#[derive(Debug)]
pub struct Malformed(pub String);

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub fn check(kind: Kind, p: &[f32]) -> Result<(), Malformed> {
    check_with_tolerance(kind, p, DecodeRules::default().sum_tolerance)
}

fn check_with_tolerance(kind: Kind, p: &[f32], sum_tolerance: f32) -> Result<(), Malformed> {
    if p.is_empty() {
        return Err(Malformed("empty probabilities".into()));
    }
    if p.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v)) {
        return Err(Malformed("probability is not finite or outside 0-1".into()));
    }
    match kind {
        Kind::Noul if p.len() != 1 => Err(Malformed("yes/no needs one probability".into())),
        Kind::Choice | Kind::Score if p.len() < 2 => Err(Malformed(
            "choice or score needs at least two probabilities".into(),
        )),
        Kind::Choice | Kind::Score if (p.iter().sum::<f32>() - 1.0).abs() > sum_tolerance => Err(
            Malformed("probabilities do not sum to 1 within tolerance".into()),
        ),
        _ => Ok(()),
    }
}

/// The index of the largest probability; ties go to the lowest index.
pub fn arg_max(p: &[f32]) -> usize {
    let mut best = 0;
    for (i, &v) in p.iter().enumerate().skip(1) {
        if v > p[best] {
            best = i;
        }
    }
    best
}

/// The answer before the abstain band. `probabilities` is what an `Answer` carries (for
/// `Noul`, one value, P(true)).
pub fn decode(kind: Kind, probabilities: &[f32]) -> Decoded {
    if probabilities.is_empty() {
        return Decoded::Unknown;
    }
    match kind {
        Kind::Choice => Decoded::Choice(arg_max(probabilities)),
        Kind::Score => Decoded::Score(arg_max(probabilities)),
        Kind::Noul => Decoded::Noul(probabilities[0] >= 0.5),
    }
}

/// `Unknown` when `p` lies strictly between `lo` and `hi`, otherwise `decoded` unchanged.
pub fn apply_abstain(decoded: Decoded, p: f32, band: (f32, f32)) -> Decoded {
    if p > band.0 && p < band.1 {
        Decoded::Unknown
    } else {
        decoded
    }
}

/// Decode with the default confidence rules and the yes/no band.
pub fn decode_with_band(kind: Kind, probabilities: &[f32], band: (f32, f32)) -> Decoded {
    decode_with_rules(kind, probabilities, band, &DecodeRules::default())
}

pub fn decode_with_rules(kind: Kind, p: &[f32], band: (f32, f32), rules: &DecodeRules) -> Decoded {
    if check_with_tolerance(kind, p, rules.sum_tolerance).is_err() {
        return Decoded::Unknown;
    }
    let decoded = decode(kind, p);
    // A reversed band disables both the band and confidence rules.
    if band.0 > band.1 {
        return decoded;
    }
    // [SOT:judge:unsure] P at or below low is no, at or above high is yes, strictly between is unsure.
    if kind == Kind::Noul {
        return match p[0] {
            v if v <= band.0 => Decoded::Noul(false),
            v if v >= band.1 => Decoded::Noul(true),
            _ => apply_abstain(decoded, p[0], band),
        };
    }
    let best = arg_max(p);
    let top = p[best];
    let second = p
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != best)
        .map(|(_, &v)| v)
        .fold(0.0, f32::max);
    // Two options use min_top alone; 2/k applies only for three or more options.
    let floor = if p.len() >= 3 {
        rules.min_top.max(2.0 / p.len() as f32)
    } else {
        rules.min_top
    };
    let entropy = -p
        .iter()
        .filter(|&&v| v > 0.0)
        .map(|&v| v * v.ln())
        .sum::<f32>()
        / (p.len() as f32).ln();
    if top < floor || top - second < rules.min_margin || entropy > rules.max_entropy {
        Decoded::Unknown
    } else {
        decoded
    }
}
