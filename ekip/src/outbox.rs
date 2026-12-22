//! Step 5: the kernel's side of holds. A person declares an outbox; agents write actions into
//! its space; the node decides each action's hold and releases it when it may go; a person
//! answers; the outbox's adapter does what was released and says so.
//!
//! Every step is a record in the log, so where an action stands is a fold over the log
//! (`Kernel::cards`), and the node's timing is a query over records it signed. The decision
//! itself is `holds::decide`, a pure function; the kinds it reads are the outbox record's data.

use crate::event::{blob_id, Body, Origin, KERNEL_SPACE};
use crate::holds::{self, Facts, Kind, Reason, Say, State, Step, Tier};
use crate::kernel::{Kernel, Op, Session, What};
use crate::{bad, Refusal, Result};
use rusqlite::OptionalExtension;
use serde::Serialize;

/// The most of a body a card shows (S5P2-F2): a blob of UTF-8 text up to this is shown whole.
/// A longer one, or bytes that are not text, is not shown, and a page cannot approve it.
pub const SHOWN_MAX: usize = 64 * 1024;

/// An adapter's error on a done is at most this many bytes: the index refuses a longer one.
const ERROR_MAX: usize = 1024;

/// The longest start of `text` that is at most `max` bytes and ends on a character boundary.
fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// The hash of what an action asks for: its body's bytes, as a person is shown them. An
/// answer names it, so that a person approves what they saw.
pub fn shown(body: &Body) -> String {
    match body {
        Body::Text(text) => blob_id(text.as_bytes()),
        Body::Blob(b) => b.blob.clone(),
    }
}

/// An outbox, as declared.
#[derive(Clone, Debug, Serialize)]
pub struct Outbox {
    pub id: String,
    pub key: String,
    pub space: String,
    pub kinds: Vec<Kind>,
}

/// One action, as a card: what it is, its hold, and where it stands.
#[derive(Clone, Debug, Serialize)]
pub struct Card {
    pub act: String,
    pub hold: String,
    pub outbox: String,
    pub kind: String,
    pub tier: Tier,
    pub by: String,
    pub origin: Origin,
    pub tainted: bool,
    /// When it leaves on its own (delay), or when it expires (approval).
    pub until: u64,
    pub state: State,
    /// A person's answer, if one was given: a yes waits for the node's next look.
    pub answered: Option<Say>,
    /// The hash a person's answer must name: what the action asks for.
    pub shown: String,
    /// The body, when it is text up to `SHOWN_MAX`: what a person reads before answering.
    pub text: Option<String>,
    /// `text` is the whole body. Only then may a page answer yes (S5P2-F2).
    pub whole: bool,
    pub size: u64,
    /// What the outside calls what was done, once it was.
    pub outside: Option<String>,
    pub error: Option<String>,
    /// C2: what the action refers to, in the order of its `refs`. What an action sends outside
    /// is among them (the adapter refuses anything else), so a person reads them before a yes.
    pub refs: Vec<Referred>,
}

impl Card {
    /// The action's body and every item it refers to were given whole: only then may a yes be
    /// given by a surface that shows them, rather than after `fetch`.
    pub fn all_whole(&self) -> bool {
        self.whole && self.refs.iter().all(|r| r.whole)
    }
}

/// C2: one item an action refers to, with the stamp the hold reads and what a person reads.
#[derive(Clone, Debug, Serialize)]
pub struct Referred {
    pub id: String,
    /// An event of this log. Anything else named (a bare blob) carries no stamp, and counts
    /// as tainted.
    pub event: bool,
    pub space: Option<String>,
    pub by: Option<String>,
    pub origin: Option<Origin>,
    pub tainted: bool,
    /// A person undid it: the action is cancelled before it goes, and refused if it went.
    pub undone: bool,
    /// Its body, when it is UTF-8 text up to `SHOWN_MAX`.
    pub text: Option<String>,
    pub whole: bool,
    pub size: u64,
}

/// One kind of action of an outbox: its tier now and why, its track record, and whether it
/// is proposed for a looser tier.
#[derive(Clone, Debug, Serialize)]
pub struct KindCard {
    pub outbox: String,
    pub space: String,
    pub kind: String,
    pub declared: Tier,
    pub inverse: bool,
    /// The tier `decide` reads now, before taint.
    pub tier: Tier,
    pub why: Reason,
    /// Actions of this kind that went through untouched: done, and not undone.
    pub through: u64,
    /// That a person said no to, or undid before they left.
    pub cancelled: u64,
    /// That a person undid after they were done.
    pub taken_back: u64,
    /// Untouched since its tier last changed.
    pub clean_run: u64,
    /// The next looser tier, when the clean run is long enough. Nothing loosens without a
    /// person's promote.
    pub proposal: Option<Tier>,
}

/// A done record as the index holds it: ok, what the outside calls it, the error.
type DoneRow = (bool, Option<String>, Option<String>);

/// What the node did at one look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    Held { act: String, tier: Tier },
    Released { act: String },
    TakenBack { act: String },
}

impl Kernel {
    /// Every outbox, first declared first. A space with several outboxes is carried by the first.
    pub fn outboxes(&self) -> Result<Vec<Outbox>> {
        self.tx(|| {
            let mut q = self.conn.prepare_cached("SELECT id, key, space, kinds FROM outboxes ORDER BY seq")?;
            let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
            let mut out: Vec<Outbox> = Vec::new();
            for row in rows {
                let (id, key, space, kinds) = row?;
                if out.iter().any(|o| o.space == space) {
                    continue;
                }
                out.push(Outbox { id, key, space, kinds: serde_json::from_str(&kinds)? });
            }
            Ok(out)
        })
    }

    pub fn outbox(&self, id: &str) -> Result<Option<Outbox>> {
        Ok(self.outboxes()?.into_iter().find(|o| o.id == id))
    }

    /// One look by the node, at `now`: hold every new action, release every held one that may
    /// go, and ask for every undone one that went to be taken back. Each is a record signed by
    /// this node. Only this node's holds and gos count here, as only its wakes do.
    pub fn step_holds(&self, now: u64) -> Result<Vec<Moved>> {
        self.tx(|| {
            let mut moved = Vec::new();
            let node = self.node.id();
            for outbox in self.outboxes()? {
                // new actions: events in its space that this node has not held
                let mut q = self.conn.prepare_cached(
                    "SELECT e.id, e.origin, e.tainted FROM events e WHERE e.space = ?1 AND e.by != ?2
                       AND NOT EXISTS (SELECT 1 FROM holds h WHERE h.act = e.id AND h.by = ?2)
                       AND NOT EXISTS (SELECT 1 FROM undone u WHERE u.undid = e.id) ORDER BY e.seq",
                )?;
                let fresh: Vec<(String, String, bool)> = q.query_map([&outbox.space, &node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
                for (act, origin, tainted) in fresh {
                    let tags = self.strings("SELECT t.tag FROM tags t JOIN events e ON e.seq = t.seq WHERE e.id = ?1", &[&act])?;
                    // exactly one do: tag of a declared kind; anything else is no action, and is
                    // never released (S5P2-F1)
                    let Ok(Some(kind)) = holds::action_kind(&tags, &outbox.kinds) else { continue };
                    // The node's own stamp, as the index holds it: outside or tainted unless this
                    // node stamped it clean. An admitted artifact reads as untainted there.
                    let tainted = tainted || origin == Origin::Outside.as_str();
                    // C2: and the stamps of what it refers to, which is what it sends: the
                    // stricter of the two decides
                    let refs = self.referred(&act)?;
                    let tainted = tainted || refs.iter().any(|r| r.tainted);
                    // Cleared: the action sends something, and every item it sends was admitted
                    // by a gate's check or written by a person, and stands. Its own taint (a
                    // session that read outside text wrote it) then does not raise it: what
                    // leaves was checked. An action that refers to nothing is never cleared.
                    let cleared = !refs.is_empty() && refs.iter().all(|r| r.event && !r.tainted && !r.undone && matches!(r.origin, Some(Origin::Admitted | Origin::Person)));
                    // the kind's tier now: declared, or as a person loosened it, or moved back
                    let now_kind = Kind { tier: self.standing(&outbox, kind)?.tier, ..kind.clone() };
                    // R2, as it stands: an item no card can show whole does not raise the tier.
                    // Where a person is asked, a yes is still refused until it was read whole
                    // (`Card::all_whole`: `fetch`, then `answer`).
                    let tier = holds::decide(Facts { kind: &now_kind, tainted, cleared });
                    let until = match tier {
                        Tier::Free => now,
                        Tier::Delay => now.saturating_add(holds::DELAY_MS),
                        Tier::Approval => now.saturating_add(holds::EXPIRY_MS),
                    };
                    let op = Op::Hold { act: act.clone(), outbox: outbox.id.clone(), kind: kind.name.clone(), tier, until };
                    self.node_record(&op, &[act.clone(), outbox.id.clone()])?;
                    moved.push(Moved::Held { act, tier });
                }
            }
            // what may go now
            for card in self.cards_inner(now)? {
                let person = card.origin == Origin::Person;
                let answer = self.answer_of(&card.hold)?;
                let go = card.state == State::Waiting
                    && match (card.tier, answer) {
                        (_, Some((Say::Yes, _))) => true,
                        (_, Some((Say::No, _))) => false,
                        // a person's own action is its own answer
                        _ if person => true,
                        (Tier::Free, None) => true,
                        (Tier::Delay, None) => now >= card.until,
                        (Tier::Approval, None) => false,
                    };
                if go {
                    self.node_record(&Op::Go { act: card.act.clone(), hold: card.hold.clone(), kind: card.kind.clone(), inverse: false }, &[card.act.clone(), card.hold.clone(), card.outbox.clone()])?;
                    moved.push(Moved::Released { act: card.act });
                    continue;
                }
                // done, then undone by a person: take it back, once, when the kind can be
                let undone = self.undone_of(&card.act)?.is_some();
                let inverse = self.outbox(&card.outbox)?.and_then(|o| o.kinds.into_iter().find(|k| k.name == card.kind)).is_some_and(|k| k.inverse);
                if undone && inverse && card.state == State::Done {
                    self.node_record(&Op::Go { act: card.act.clone(), hold: card.hold.clone(), kind: card.kind.clone(), inverse: true }, &[card.act.clone(), card.hold.clone(), card.outbox.clone()])?;
                    moved.push(Moved::TakenBack { act: card.act });
                }
            }
            Ok(moved)
        })
    }

    /// A kind's history, in the order of the log: a person's promotes, and every no or undo of
    /// one of its actions this node held. Then the fold.
    fn history(&self, outbox: &str, kind: &str) -> Result<Vec<(i64, Step)>> {
        let node = self.own.clone();
        let mut steps: Vec<(i64, Step)> = Vec::new();
        let mut q = self.conn.prepare_cached("SELECT id, by, tier, seq FROM promotes WHERE outbox = ?1 AND kind = ?2")?;
        let rows: Vec<(String, String, String, i64)> = q.query_map([outbox, kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        for (record, by, tier, seq) in rows {
            if let Some(tier) = Tier::parse(&tier) {
                steps.push((seq, Step::Promote { tier, by, record }));
            }
        }
        // the first answer to each hold counts, and only a no moves a kind back; at most once
        // per action, even if a person both answers no and undoes the same action
        let mut backs: std::collections::HashMap<String, (i64, String, String)> = std::collections::HashMap::new();
        let mut add_back = |act: String, record: String, by: String, seq: i64| match backs.entry(act) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert((seq, record, by));
            }
            std::collections::hash_map::Entry::Occupied(mut e) if seq < e.get().0 => {
                e.insert((seq, record, by));
            }
            _ => {}
        };
        let mut q = self.conn.prepare_cached(
            "SELECT h.act, a.id, a.by, a.seq FROM answers a JOIN holds h ON h.id = a.hold
              WHERE h.outbox = ?1 AND h.kind = ?2 AND h.by = ?3 AND a.say = 'no'
                AND a.seq = (SELECT MIN(b.seq) FROM answers b WHERE b.hold = a.hold)",
        )?;
        let rows: Vec<(String, String, String, i64)> = q.query_map([outbox, kind, &node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        for (act, record, by, seq) in rows {
            add_back(act, record, by, seq);
        }
        // every undo of an action of this kind in the outbox's space, held yet or not: an undo
        // before the node looked is a person cancelling it too
        // An undo counts for the one kind the action was held as; one not yet held counts for
        // the kind of its one do: tag, and an event with several counts for none (S5P2-F1)
        let mut q = self.conn.prepare_cached(
            "SELECT e.id, u.id, u.by, u.seq FROM undone u JOIN events e ON e.id = u.undid JOIN outboxes o ON o.id = ?1 AND o.space = e.space
              WHERE EXISTS (SELECT 1 FROM holds h WHERE h.act = e.id AND h.by = ?3 AND h.kind = ?4)
                 OR (NOT EXISTS (SELECT 1 FROM holds h WHERE h.act = e.id AND h.by = ?3)
                     AND EXISTS (SELECT 1 FROM tags t WHERE t.seq = e.seq AND t.tag = ?2)
                     AND (SELECT COUNT(*) FROM tags t WHERE t.seq = e.seq AND t.tag LIKE 'do:%') = 1)",
        )?;
        let tag = format!("{}{kind}", holds::DO);
        let rows: Vec<(String, String, String, i64)> = q.query_map([outbox, tag.as_str(), node.as_str(), kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        for (act, record, by, seq) in rows {
            add_back(act, record, by, seq);
        }
        steps.extend(backs.into_values().map(|(seq, record, by)| (seq, Step::Back { by, record })));
        steps.sort_by_key(|(seq, _)| *seq);
        Ok(steps)
    }

    fn standing(&self, outbox: &Outbox, kind: &Kind) -> Result<holds::Standing> {
        let steps: Vec<Step> = self.history(&outbox.id, &kind.name)?.into_iter().map(|(_, s)| s).collect();
        Ok(holds::fold(kind.tier, kind.inverse, &steps))
    }

    /// Every kind of every outbox, with its tier, why, record and proposal, at `now`.
    pub fn kinds(&self, now: u64) -> Result<Vec<KindCard>> {
        self.tx(|| {
            let cards = self.cards_inner(now)?;
            let node = self.own.clone();
            let mut out = Vec::new();
            for outbox in self.outboxes()? {
                for kind in &outbox.kinds {
                    let history = self.history(&outbox.id, &kind.name)?;
                    let steps: Vec<Step> = history.iter().map(|(_, s)| s.clone()).collect();
                    let standing = holds::fold(kind.tier, kind.inverse, &steps);
                    let mine: Vec<&Card> = cards.iter().filter(|c| c.outbox == outbox.id && c.kind == kind.name).collect();
                    // done and then undone is taken back, whether or not the node has yet asked
                    // the adapter to take it back
                    let mut undone = std::collections::HashSet::new();
                    for c in &mine {
                        if self.undone_of(&c.act)?.is_some() {
                            undone.insert(c.act.clone());
                        }
                    }
                    let untouched = |c: &&&Card| c.state == State::Done && !undone.contains(&c.act);
                    let through = mine.iter().filter(untouched).count() as u64;
                    let taken_back = mine.iter().filter(|c| matches!(c.state, State::Reverted | State::Reverting | State::RevertFailed) || (c.state == State::Done && undone.contains(&c.act))).count() as u64;
                    let cancelled = mine.iter().filter(|c| c.state == State::Cancelled).count() as u64;
                    // the clean run: done and untouched, held since the last step of its history
                    // or the last failed forward action of this kind
                    let last_failed: Option<i64> = self
                        .conn
                        .prepare_cached(
                            "SELECT MAX(d.seq) FROM dones d
                               JOIN gos g ON g.id = d.go AND g.by = ?3 AND g.inverse = 0
                               JOIN holds h ON h.act = g.act AND h.by = ?3 AND h.outbox = ?1 AND h.kind = ?2
                              WHERE d.ok = 0
                                AND d.seq = (SELECT MIN(d2.seq) FROM dones d2 WHERE d2.go = d.go)
                                AND g.seq = (SELECT MIN(g2.seq) FROM gos g2 WHERE g2.act = g.act AND g2.by = ?3 AND g2.inverse = 0)
                                AND h.seq = (SELECT MIN(h2.seq) FROM holds h2 WHERE h2.act = h.act AND h2.by = ?3)",
                        )?
                        .query_row([&outbox.id, &kind.name, &node], |r| r.get(0))?;
                    let since = history.last().map(|(seq, _)| *seq).unwrap_or(0).max(last_failed.unwrap_or(0));
                    let mut q = self.conn.prepare_cached("SELECT act FROM holds WHERE outbox = ?1 AND kind = ?2 AND by = ?3 AND seq > ?4")?;
                    let acts: Vec<String> = q.query_map(rusqlite::params![outbox.id, kind.name, node, since], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                    let clean_run = mine.iter().filter(untouched).filter(|c| c.origin != Origin::Person && acts.contains(&c.act)).count() as u64;
                    let proposal = (kind.inverse && standing.tier > Tier::Free && clean_run >= holds::PROMOTE_AFTER as u64).then(|| standing.tier.down());
                    out.push(KindCard {
                        outbox: outbox.id.clone(),
                        space: outbox.space.clone(),
                        kind: kind.name.clone(),
                        declared: kind.tier,
                        inverse: kind.inverse,
                        tier: standing.tier,
                        why: standing.why,
                        through,
                        cancelled,
                        taken_back,
                        clean_run,
                        proposal,
                    });
                }
            }
            Ok(out)
        })
    }

    fn node_record(&self, op: &Op, refs: &[String]) -> Result<()> {
        self.write(&self.node, KERNEL_SPACE, None, Body::Text(serde_json::to_string(op)?), refs, &[], None, false)?;
        Ok(())
    }

    /// The first answer to a hold, and the clock of its line.
    fn answer_of(&self, hold: &str) -> Result<Option<(Say, u64)>> {
        let row: Option<(String, i64)> = self.conn.prepare_cached("SELECT say, ms FROM answers WHERE hold = ?1 ORDER BY seq LIMIT 1")?.query_row([hold], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        Ok(row.map(|(say, ms)| (if say == "yes" { Say::Yes } else { Say::No }, ms as u64)))
    }

    /// Every action this node held, newest first, with where it stands at `now`.
    pub fn cards(&self, now: u64) -> Result<Vec<Card>> {
        self.tx(|| {
            let mut cards = self.cards_inner(now)?;
            cards.reverse();
            Ok(cards)
        })
    }

    fn cards_inner(&self, now: u64) -> Result<Vec<Card>> {
        // the node whose holds count: this one, or for a view the one it believes
        let node = self.own.clone();
        let mut q = self.conn.prepare_cached(
            "SELECT h.id, h.act, h.outbox, h.kind, h.tier, h.until, e.by, e.origin, e.tainted, e.event
               FROM holds h JOIN events e ON e.id = h.act WHERE h.by = ?1
                AND h.seq = (SELECT MIN(g.seq) FROM holds g WHERE g.act = h.act AND g.by = ?1) ORDER BY h.seq",
        )?;
        type Row = (String, String, String, String, String, i64, String, String, bool, String);
        let rows: Vec<Row> = q
            .query_map([&node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut cards = Vec::new();
        for (hold, act, outbox, kind, tier, until, by, origin, tainted, event) in rows {
            let event: crate::Event = serde_json::from_str(&event)?;
            let (text, size) = match &event.body {
                Body::Text(t) => (Some(t.clone()), t.len() as u64),
                Body::Blob(b) => match self.store.blob_size(&b.blob) {
                    Some(size) if size <= SHOWN_MAX as u64 => match self.store.get(&b.blob) {
                        Ok(Some(bytes)) if bytes.len() <= SHOWN_MAX => {
                            let size = bytes.len() as u64;
                            (String::from_utf8(bytes).ok(), size)
                        }
                        Ok(Some(bytes)) => (None, bytes.len() as u64),
                        _ => (None, size),
                    },
                    Some(size) => (None, size),
                    None => (None, 0),
                },
            };
            let whole = text.as_ref().is_some_and(|t| t.len() as u64 == size);
            let tier = Tier::parse(&tier).unwrap_or(Tier::Approval);
            let until = until as u64;
            let gos: Vec<(String, bool)> = {
                let mut g = self.conn.prepare_cached("SELECT id, inverse FROM gos WHERE act = ?1 AND by = ?2 ORDER BY seq")?;
                let rows = g.query_map([&act, &node], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
                rows
            };
            let done = |go: &str| -> Result<Option<DoneRow>> {
                Ok(self.conn.prepare_cached("SELECT ok, outside, error FROM dones WHERE go = ?1 ORDER BY seq LIMIT 1")?.query_row([go], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?)
            };
            let forward = gos.iter().find(|g| !g.1);
            let back = gos.iter().find(|g| g.1);
            let answer = self.answer_of(&hold)?;
            let refs = self.referred_of(&event)?;
            // C2: an action whose referred item a person undid is cancelled with it
            let undone = self.undone_of(&act)?.is_some() || refs.iter().any(|r| r.undone);
            let tainted = tainted || refs.iter().any(|r| r.tainted);
            let (mut outside, mut error) = (None, None);
            let state = match (forward, back) {
                (Some(f), Some(b)) => {
                    if let Some((true, o, _)) = done(&f.0)? {
                        outside = o;
                    }
                    match done(&b.0)? {
                        Some((true, ..)) => State::Reverted,
                        Some((false, _, e)) => {
                            error = e;
                            State::RevertFailed
                        }
                        None => State::Reverting,
                    }
                }
                (Some(f), None) => match done(&f.0)? {
                    Some((true, o, _)) => {
                        outside = o;
                        State::Done
                    }
                    Some((false, _, e)) => {
                        error = e;
                        State::Failed
                    }
                    None => State::Going,
                },
                (None, _) => {
                    if undone || matches!(answer, Some((Say::No, _))) {
                        State::Cancelled
                    } else if tier == Tier::Approval && origin != Origin::Person.as_str() && now >= until && !matches!(answer, Some((Say::Yes, ms)) if ms <= until) {
                        State::Expired
                    } else {
                        State::Waiting
                    }
                }
            };
            let origin = Origin::parse(&origin).unwrap_or(Origin::Outside);
            cards.push(Card { act, hold, outbox, kind, tier, by, origin, tainted, until, state, answered: answer.map(|a| a.0), shown: shown(&event.body), text, whole, size, outside, error, refs });
        }
        Ok(cards)
    }
}

impl Kernel {
    /// C2: what the action with this id refers to.
    fn referred(&self, act: &str) -> Result<Vec<Referred>> {
        match self.found_any(act)? {
            Some(event) => self.referred_of(&event),
            None => Ok(Vec::new()),
        }
    }

    /// C2: each ref of an event: its stamp as the index holds it, whether a person undid it,
    /// and its body as a person is shown it. Duplicates are named once.
    fn referred_of(&self, event: &crate::Event) -> Result<Vec<Referred>> {
        let mut out: Vec<Referred> = Vec::new();
        for id in &event.refs {
            if out.iter().any(|r| &r.id == id) {
                continue;
            }
            out.push(self.resolve_inner(id, false)?.0);
        }
        Ok(out)
    }

    /// R2: one item an action refers to, as its card shows it, and its bytes: what an adapter
    /// is handed to send. The card and the adapter both go through here, so what was shown is
    /// what is sent, by construction. An event is its body (inline, or its blob's bytes); any
    /// other id is the bytes stored under it, and carries no stamp. Bytes are `None` when
    /// nothing is stored under the id on this node.
    pub(crate) fn resolve(&self, id: &str) -> Result<(Referred, Option<Vec<u8>>)> {
        self.resolve_inner(id, true)
    }

    fn resolve_inner(&self, id: &str, need_bytes: bool) -> Result<(Referred, Option<Vec<u8>>)> {
        let row: Option<(String, String, bool)> = self.conn.prepare_cached("SELECT event, origin, tainted FROM events WHERE id = ?1")?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let undone = self.undone_of(id)?.is_some();
        let shown_bytes = |bytes: &Option<Vec<u8>>| -> (Option<String>, bool, u64) {
            let size = bytes.as_ref().map_or(0, |b| b.len() as u64);
            let text = bytes.as_ref().filter(|b| b.len() <= SHOWN_MAX).and_then(|b| String::from_utf8(b.clone()).ok());
            let whole = text.is_some();
            (text, whole, size)
        };
        let load_blob = |hash: &str| -> (Option<String>, bool, u64, Option<Vec<u8>>) {
            if need_bytes {
                let bytes = self.store.get(hash).ok().flatten();
                let (text, whole, size) = shown_bytes(&bytes);
                return (text, whole, size, bytes);
            }
            match self.store.blob_size(hash) {
                Some(size) if size <= SHOWN_MAX as u64 => match self.store.get(hash).ok().flatten() {
                    Some(bytes) => {
                        let (text, whole, actual) = shown_bytes(&Some(bytes));
                        (text, whole, actual, None)
                    }
                    None => (None, false, size, None),
                },
                Some(size) => (None, false, size, None),
                None => (None, false, 0, None),
            }
        };
        Ok(match row {
            Some((json, origin, tainted)) => {
                let found: crate::Event = serde_json::from_str(&json)?;
                let origin = Origin::parse(&origin).unwrap_or(Origin::Outside);
                let (text, whole, size, bytes) = match &found.body {
                    Body::Text(t) => {
                        let bytes = Some(t.clone().into_bytes());
                        let (text, whole, size) = shown_bytes(&bytes);
                        (text, whole, size, if need_bytes { bytes } else { None })
                    }
                    Body::Blob(b) => load_blob(&b.blob),
                };
                (Referred { id: id.to_string(), event: true, space: Some(found.space), by: Some(found.by), origin: Some(origin), tainted: tainted || origin == Origin::Outside, undone, text, whole, size }, bytes)
            }
            None => {
                // a blob, or anything else: nobody stamped it, so it counts as tainted
                let (text, whole, size, bytes) = load_blob(id);
                (Referred { id: id.to_string(), event: false, space: None, by: None, origin: None, tainted: true, undone, text, whole, size }, bytes)
            }
        })
    }

    /// The kinds of the outbox whose space this is, if it is one's.
    pub(crate) fn outbox_kinds_of(&self, space: &str) -> Result<Option<Vec<Kind>>> {
        let kinds: Option<String> = self.conn.prepare_cached("SELECT kinds FROM outboxes WHERE space = ?1 ORDER BY seq LIMIT 1")?.query_row([space], |r| r.get(0)).optional()?;
        kinds.map(|k| serde_json::from_str(&k).map_err(Into::into)).transpose()
    }

    /// Events in an outbox's space that look like actions and are not: more than one `do:`
    /// tag, or one naming no declared kind. Written around the kernel, since `emit` refuses
    /// them. Never held, never released. The event's id, and why.
    pub fn not_actions(&self) -> Result<Vec<(String, String)>> {
        let outboxes = self.outboxes()?;
        self.tx(|| {
            let mut out = Vec::new();
            for o in &outboxes {
                let ids = self.strings("SELECT DISTINCT e.id FROM events e JOIN tags t ON t.seq = e.seq WHERE e.space = ?1 AND t.tag LIKE 'do:%' ORDER BY e.seq", &[&o.space])?;
                for id in ids {
                    let tags = self.strings("SELECT t.tag FROM tags t JOIN events e ON e.seq = t.seq WHERE e.id = ?1", &[&id])?;
                    if let Err(why) = holds::action_kind(&tags, &o.kinds) {
                        out.push((id, why));
                    }
                }
            }
            Ok(out)
        })
    }
}

impl Session<'_> {
    /// Declare an outbox: a space whose events tagged `do:<kind>` are actions, the adapter key
    /// that carries them, and each kind's base hold. For a person who holds root.
    pub fn declare_outbox(&self, space: &str, key: &str, kinds: &[Kind]) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(via) = k.person_record(&me)? else { return bad("only a person declares an outbox") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("declaring an outbox takes a root grant") };
            Ok(self.record(Some(via), &Op::Outbox { key: key.to_string(), space: space.to_string(), kinds: kinds.to_vec() }, &[space.to_string(), root])?.id)
        })
    }

    /// A person's answer to a held or delayed action. `shown` must be the hash of what the
    /// action asks for, as the person was shown it: an answer to something else is refused.
    pub fn answer(&self, hold: &str, say: Say, shown_hash: &str) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(via) = k.person_record(&me)? else { return bad("only a person answers a hold") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("answering takes a root grant") };
            let act: Option<String> = k.conn.prepare_cached("SELECT act FROM holds WHERE id = ?1 AND by = ?2")?.query_row([hold, &k.own], |r| r.get(0)).optional()?;
            let Some(act) = act else { return bad(format!("{hold} is not a hold of this node")) };
            let Some(found) = k.found_any(&act)? else { return bad("the action is not in the log") };
            if shown(&found.body) != shown_hash {
                return bad("what was shown is not what the action asks for: look at it again");
            }
            if k.answer_of(hold)?.is_some() {
                return bad(format!("{hold} is already answered"));
            }
            let card = k.cards_inner(k.now())?.into_iter().find(|c| c.hold == hold);
            if card.is_none_or(|c| c.state != State::Waiting) {
                return bad("this action is not waiting: it went, was cancelled, or expired");
            }
            Ok(self.record(Some(via), &Op::Answer { hold: hold.to_string(), say, shown: shown_hash.to_string() }, &[hold.to_string(), root])?.id)
        })
    }

    /// Check whether this session belongs to a person holding a root grant, as `promote` requires.
    pub fn promote_allowed(&self) -> Result<()> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            if k.person_record(&me)?.is_none() {
                return bad("only a person loosens a kind of action");
            }
            if k.grant_for(&me, What::Root, None, false)?.is_none() {
                return bad("loosening takes a root grant");
            }
            Ok(())
        })
    }

    /// Loosen a kind of action of an outbox to `tier`, as a person who holds root. Only to a
    /// tier looser than the kind's now, and never for a kind with no inverse. A proposal from
    /// the track record is what usually asks for this; a person may loosen without one.
    pub fn promote(&self, outbox: &str, kind: &str, tier: Tier) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(via) = k.person_record(&me)? else { return bad("only a person loosens a kind of action") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("loosening takes a root grant") };
            let Some(o) = k.outbox(outbox)? else { return bad(format!("{outbox} is not an outbox")) };
            let Some(declared) = o.kinds.iter().find(|x| x.name == kind) else { return bad(format!("the outbox carries no kind named {kind}")) };
            if !declared.inverse {
                return bad(format!("{kind} cannot be taken back: it is held for a person, whatever its record. If its adapter can take it back now, declare it anew first: ekip outbox <name> --change --kind {kind}=approval"));
            }
            let now = k.standing(&o, declared)?.tier;
            if tier >= now {
                return bad(format!("{kind} is at {} now: a promote loosens", now.as_str()));
            }
            Ok(self.record(Some(via), &Op::Promote { outbox: outbox.to_string(), kind: kind.to_string(), tier }, &[outbox.to_string(), root])?.id)
        })
    }

    /// Declare the kinds of an outbox anew, as a person who holds root: the whole list. This is
    /// how a kind stops being final once its adapter can take it back, and how a kind is added.
    /// An action already held keeps the hold it was given.
    pub fn declare_kinds(&self, outbox: &str, kinds: &[Kind]) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            let Some(via) = k.person_record(&me)? else { return bad("only a person declares the kinds of an outbox") };
            let Some(root) = k.grant_for(&me, What::Root, None, false)? else { return bad("declaring the kinds of an outbox takes a root grant") };
            if k.outbox(outbox)?.is_none() {
                return bad(format!("{outbox} is not an outbox"));
            }
            Ok(self.record(Some(via), &Op::Kinds { outbox: outbox.to_string(), kinds: kinds.to_vec() }, &[outbox.to_string(), root])?.id)
        })
    }

    /// The adapter says it did what a go asked, or failed. Written with the adapter's key, the
    /// outbox as `via`.
    pub fn done(&self, outbox: &str, go: &str, ok: bool, outside: Option<&str>, error: Option<&str>) -> Result<String> {
        let (k, me) = (self.k, self.who.id());
        k.tx(|| {
            if k.outbox(outbox)?.is_none_or(|o| o.key != me) {
                return Err(Refusal::NoWriteGrant.into());
            }
            let op = Op::Done { go: go.to_string(), ok, outside: outside.map(String::from), error: error.map(|e| cut(e, ERROR_MAX)) };
            Ok(self.record(Some(outbox.to_string()), &op, &[go.to_string(), outbox.to_string()])?.id)
        })
    }
}

impl Kernel {
    /// An event by id, as it was written.
    pub(crate) fn found_any(&self, id: &str) -> Result<Option<crate::Event>> {
        let row: Option<String> = self.conn.prepare_cached("SELECT event FROM events WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()?;
        row.map(|e| serde_json::from_str(&e).map_err(Into::into)).transpose()
    }

    /// The kernel's clock.
    pub fn now(&self) -> u64 {
        (self.clock)()
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        // `cut` is a prefix, never longer than asked, and whole when it fits.
        #[test]
        fn cut_is_a_bounded_prefix(text in "\\PC{0,60}", max in 0usize..80) {
            let got = cut(&text, max);
            prop_assert!(got.len() <= max);
            prop_assert!(text.starts_with(&got));
            if text.len() <= max {
                prop_assert_eq!(&got, &text);
            }
            // the longest such prefix: one more character would not fit
            if let Some(next) = text[got.len()..].chars().next() { prop_assert!(got.len() + next.len_utf8() > max); }
        }
    }
}
