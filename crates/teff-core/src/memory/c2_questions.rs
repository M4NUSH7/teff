//! Questions for a generated C2 store, in the format the memory eval reads.

use super::c2::{C2Store, PlantedEvent, codeword};
use super::eval::{Category, EvalSet, Phrasing, Question};

/// Questions in the full list: 740 planted events plus 60 abstention.
const FULL: usize = 800;
/// Blocks of 80 questions; one block holds 6 to 10 of each category.
const BLOCKS: usize = 10;
/// Questions per category inside one block, in `Category::ALL` order.
const SHARE: [usize; 10] = [8, 8, 10, 8, 10, 8, 10, 6, 6, 6];
/// Code words from here up belong to no planted event.
const UNPLANTED: usize = 100_000;

/// The first `count` of the 800 generated questions (cut at 800).
// [SOT:mem:c2-questions] Same shares as the pinned set; no question quotes a gold id.
pub fn c2_questions(store: &C2Store, count: usize) -> EvalSet {
    let queues: Vec<Vec<&PlantedEvent>> = Category::ALL
        .iter()
        .map(|c| store.plan.events.iter().filter(|e| e.kind.category() == *c).collect())
        .collect();
    let mut cursors = [0usize; SHARE.len()];
    let mut serials = [0usize; SHARE.len()];
    let mut abstention = 0usize;
    let mut questions = Vec::with_capacity(FULL);
    for _ in 0..BLOCKS {
        for (at, category) in Category::ALL.iter().enumerate() {
            for _ in 0..SHARE[at] {
                let phrased_by = if questions.len() % 2 == 0 { Phrasing::Author } else { Phrasing::Second };
                serials[at] += 1;
                let id = format!("c2-{}-{:03}", category.as_str(), serials[at]);
                let (text, gold) = if *category == Category::Abstention {
                    let n = UNPLANTED + abstention;
                    abstention += 1;
                    let code = codeword(store.seed, n);
                    let module = &store.plan.events[n % store.plan.events.len()].module;
                    (question_text(*category, phrased_by, &code, None, module), Vec::new())
                } else {
                    let event = queues[at][cursors[at]];
                    cursors[at] += 1;
                    (
                        question_text(*category, phrased_by, &event.code, event.code2.as_deref(), &event.module),
                        event.gold.clone(),
                    )
                };
                questions.push(Question {
                    id,
                    category: *category,
                    text,
                    pinned_commit: format!("c2-seed-{}", store.seed),
                    pinned_date: "2026-01-01".to_string(),
                    gold,
                    phrased_by,
                });
            }
        }
    }
    questions.truncate(count.min(FULL));
    EvalSet { questions }
}

/// The set as the question file format; `EvalSet::parse` reads it back to an equal set.
pub fn to_toml(set: &EvalSet) -> String {
    let mut out = String::new();
    for q in &set.questions {
        let gold: Vec<String> = q.gold.iter().map(|g| quoted(g)).collect();
        let by = match q.phrased_by {
            Phrasing::Author => "author",
            Phrasing::Second => "second",
        };
        out.push_str("[[question]]\n");
        out.push_str(&format!("id = {}\n", quoted(&q.id)));
        out.push_str(&format!("category = {}\n", quoted(q.category.as_str())));
        out.push_str(&format!("text = {}\n", quoted(&q.text)));
        out.push_str(&format!("pinned_commit = {}\n", quoted(&q.pinned_commit)));
        out.push_str(&format!("pinned_date = {}\n", quoted(&q.pinned_date)));
        out.push_str(&format!("gold = [{}]\n", gold.join(", ")));
        out.push_str(&format!("phrased_by = {}\n\n", quoted(by)));
    }
    out
}

/// A TOML basic string with `\` and `"` escaped.
fn quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// The first and second template of a category; the second shares no verb with the first.
fn question_text(category: Category, phrased_by: Phrasing, code: &str, code2: Option<&str>, module: &str) -> String {
    let second = phrased_by == Phrasing::Second;
    match category {
        Category::Who if second => format!("Which role settled the {code} guard in {module}?"),
        Category::Who => format!("Who fixed the {code} guard in {module}?"),
        Category::When if second => format!("Date of the {module} run that touched {code}"),
        Category::When => format!("When did the {code} migration run in {module}?"),
        Category::Why if second => format!("Which reason put {code} in {module}?"),
        Category::Why => format!("Why does {module} use {code}?"),
        Category::Where if second => format!("{code} path inside {module}"),
        Category::Where => format!("Where does {code} live in {module}?"),
        Category::Decision if second => format!("{module} and {code}: which choice was recorded?"),
        Category::Decision => format!("What did the {module} team decide about {code}?"),
        Category::Tried if second => format!("{code} attempt in {module}: why dropped?"),
        Category::Tried => format!("What did the {module} team try with {code}?"),
        Category::Failed if second => format!("{code} {module} breakage cause"),
        Category::Failed => format!("What went wrong with {code} in {module}?"),
        Category::Superseded if second => format!("{module} after {code}: which note stands now?"),
        Category::Superseded => format!("Which memory replaced {code} in {module}?"),
        Category::MultiHop if second => format!("{code} and {} chain inside {module}", code2.unwrap_or_default()),
        Category::MultiHop => format!("Which link joins {code} and {} in {module}?", code2.unwrap_or_default()),
        Category::Abstention if second => format!("{code} in {module}: which note explains it?"),
        Category::Abstention => format!("What did the {code} plan change in {module}?"),
    }
}
