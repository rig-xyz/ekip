//! Step 5: holds. Whether an action that reaches outside runs now, after a window, or waits
//! for a person, decided for each action from facts in the log.
//!
//! The table is data. A person declares an outbox (`Op::Outbox`): a space, the adapter's key,
//! and for each kind of action it carries a base tier and whether the adapter can take it
//! back. Nothing here knows a kind by name. `decide` is a pure function of that declaration
//! and of the action's own stamp, which is the node's: the index counts an event as tainted
//! unless this node stamped it clean (`kernel::Found`), so a writer cannot supply it.

use serde::{Deserialize, Serialize};

/// How long a delayed action waits before it leaves, unless a person cancels it.
pub const DELAY_MS: u64 = 10 * 60 * 1000;
/// How long an action held for a person waits for an answer. Then it is not done.
pub const EXPIRY_MS: u64 = 48 * 60 * 60 * 1000;
/// The tag an action carries: `do:` and the name of its kind.
pub const DO: &str = "do:";
/// How many actions of a kind must go through untouched, since its tier last changed, before
/// the kind is proposed for the next looser tier. A proposal only: a person loosens.
/// Step 6a: five, the owner's number while dogfooding, so that a proposal is felt.
pub const PROMOTE_AFTER: usize = 5;

/// The three holds, from loosest to strictest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Runs now. Shown, and undone with one command.
    Free,
    /// Runs after a window unless a person cancels it.
    Delay,
    /// Waits for a person's answer. Expires to "not done".
    Approval,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Free => "free",
            Tier::Delay => "delay",
            Tier::Approval => "approval",
        }
    }

    pub fn parse(s: &str) -> Option<Tier> {
        match s {
            "free" => Some(Tier::Free),
            "delay" => Some(Tier::Delay),
            "approval" => Some(Tier::Approval),
            _ => None,
        }
    }

    /// One step looser, at least free.
    pub fn down(self) -> Tier {
        match self {
            Tier::Approval => Tier::Delay,
            _ => Tier::Free,
        }
    }

    /// One step stricter, at most approval.
    pub fn up(self) -> Tier {
        match self {
            Tier::Free => Tier::Delay,
            _ => Tier::Approval,
        }
    }
}

/// A person's answer to an action held or delayed for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Say {
    /// Let it go now.
    Yes,
    /// It is not done.
    No,
}

/// One kind of action an outbox carries, as a person declared it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kind {
    /// What an action of this kind is tagged with, after `do:`. A label.
    pub name: String,
    /// The hold before taint.
    pub tier: Tier,
    /// The adapter can take it back. Without an inverse an action is held for a person,
    /// whatever its declared tier: a write that cannot be undone is never free or delayed.
    pub inverse: bool,
}

impl Kind {
    pub fn well_formed(&self) -> bool {
        crate::event::label_ok(&self.name, 64) && !self.name.is_empty()
    }
}

/// Which kind of an outbox an event is an action of: none when it carries no `do:` tag; an
/// error, and no action, when it carries more than one or one that names no declared kind
/// (S5P2-F1). An action is one `do:` tag of a declared kind, and is held as that kind alone.
pub fn action_kind<'a>(tags: &[String], kinds: &'a [Kind]) -> std::result::Result<Option<&'a Kind>, String> {
    let named: Vec<&str> = tags.iter().filter_map(|t| t.strip_prefix(DO)).collect();
    match named.as_slice() {
        [] => Ok(None),
        [one] => kinds.iter().find(|k| k.name == *one).map(Some).ok_or_else(|| format!("{DO}{one} names no kind of this outbox")),
        _ => Err(format!("it carries more than one {DO} tag")),
    }
}

/// One thing in a kind's history that moves its tier, in the order of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// A person's `promote` record: the kind's tier is this from here on.
    Promote { tier: Tier, by: String, record: String },
    /// A person's no to one of its actions, or an undo of one: one tier stricter, at once.
    Back { by: String, record: String },
}

/// Why a kind is at its tier: the step that put it there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "how", rename_all = "snake_case")]
pub enum Reason {
    /// As the outbox declared it (approval for a kind with no inverse).
    Declared,
    /// A person's promote record.
    Promoted { by: String, record: String },
    /// A person's no or undo, by its record.
    MovedBack { by: String, record: String },
}

/// Where a kind stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Standing {
    pub tier: Tier,
    pub why: Reason,
}

/// A kind's tier, from its declaration and its history: a pure fold. A person's promote sets
/// it; a no or an undo moves it one tier stricter, but never past what was declared. A kind
/// with no inverse is held for a person whatever happens. Taint is not here: `decide` adds it
/// to each action, on top of this.
pub fn fold(declared: Tier, inverse: bool, steps: &[Step]) -> Standing {
    if !inverse {
        return Standing { tier: Tier::Approval, why: Reason::Declared };
    }
    let mut now = Standing { tier: declared, why: Reason::Declared };
    for step in steps {
        match step {
            Step::Promote { tier, by, record } => now = Standing { tier: *tier, why: Reason::Promoted { by: by.clone(), record: record.clone() } },
            Step::Back { by, record } => {
                if now.tier < declared {
                    now = Standing { tier: now.tier.up(), why: Reason::MovedBack { by: by.clone(), record: record.clone() } };
                }
            }
        }
    }
    now
}

/// The facts about one action that its hold depends on.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    pub kind: &'a Kind,
    /// The node's own stamp says the action is tainted, or it is from outside.
    pub tainted: bool,
    /// The artifact was cleared: admitted by a mechanical gate, or signed off by a person. For
    /// an action the node reads it from what the action sends: every item it refers to was
    /// admitted or is a person's (`outbox.rs`).
    pub cleared: bool,
}

/// The hold of an action: the kind's base tier, approval when it has no inverse, one step
/// stricter when the action is tainted and was not cleared.
pub fn decide(f: Facts) -> Tier {
    let base = if f.kind.inverse { f.kind.tier } else { Tier::Approval };
    if f.tainted && !f.cleared {
        base.up()
    } else {
        base
    }
}

/// Where an action stands, as a fold over its records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Waiting for its window, or for an answer.
    Waiting,
    /// Released to its adapter, which has not said it is done.
    Going,
    /// The adapter did it.
    Done,
    /// The adapter tried and failed.
    Failed,
    /// A person said no, or undid it before it left.
    Cancelled,
    /// Held for a person who did not answer in time: not done.
    Expired,
    /// It was done, then undone, and the adapter took it back.
    Reverted,
    /// It was done, then undone, and taking it back is on its way.
    Reverting,
    /// It was done, then undone, and the adapter refused or failed to take it back.
    #[serde(rename = "revert_failed")]
    RevertFailed,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn promote(tier: Tier) -> Step {
        Step::Promote { tier, by: "p".into(), record: "r".into() }
    }
    fn back() -> Step {
        Step::Back { by: "p".into(), record: "u".into() }
    }

    #[test]
    fn the_fold_loosens_only_by_a_person_and_moves_back_one_tier_at_a_time() {
        assert_eq!(fold(Tier::Approval, true, &[]).tier, Tier::Approval);
        assert_eq!(fold(Tier::Approval, true, &[promote(Tier::Delay)]).tier, Tier::Delay);
        assert_eq!(fold(Tier::Approval, true, &[promote(Tier::Delay), promote(Tier::Free)]).tier, Tier::Free);
        assert_eq!(fold(Tier::Approval, true, &[promote(Tier::Free), back()]).tier, Tier::Delay);
        assert_eq!(fold(Tier::Approval, true, &[promote(Tier::Free), back(), back()]).tier, Tier::Approval);
        // never stricter than declared, by a move back
        assert_eq!(fold(Tier::Delay, true, &[back(), back()]).tier, Tier::Delay);
        // a kind with no inverse is never loosened
        assert_eq!(fold(Tier::Free, false, &[promote(Tier::Free)]).tier, Tier::Approval);
        // the last step says why
        assert!(matches!(fold(Tier::Approval, true, &[promote(Tier::Free), back()]).why, Reason::MovedBack { .. }));
        assert!(matches!(fold(Tier::Approval, true, &[]).why, Reason::Declared));
    }

    fn kind(tier: Tier, inverse: bool) -> Kind {
        Kind { name: "k".into(), tier, inverse }
    }

    #[test]
    fn the_hold_is_the_kinds_unless_taint_or_no_inverse_raise_it() {
        let cases = [
            (Tier::Free, true, false, false, Tier::Free),
            (Tier::Free, true, true, false, Tier::Delay),
            (Tier::Free, true, true, true, Tier::Free),
            (Tier::Delay, true, false, false, Tier::Delay),
            (Tier::Delay, true, true, false, Tier::Approval),
            (Tier::Approval, true, true, false, Tier::Approval),
            (Tier::Free, false, false, false, Tier::Approval),
            (Tier::Free, false, true, true, Tier::Approval),
        ];
        for (tier, inverse, tainted, cleared, want) in cases {
            let k = kind(tier, inverse);
            assert_eq!(decide(Facts { kind: &k, tainted, cleared }), want, "{tier:?} inverse {inverse} tainted {tainted} cleared {cleared}");
        }
    }
}
