//! Who wakes next, and when: a pure function over typed inputs. No clock is read here, no file
//! and no index: the node hands in what it found and applies what comes back. A later step lets
//! a verified policy replace `plan`.

/// The dials of the wake loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Triggers that fall within this long of the first one become one wake.
    pub window_ms: u64,
    /// Up to this much more, different for each agent, so that one message to many agents
    /// does not wake them all in the same instant.
    pub jitter_ms: u64,
    /// How many sessions run at once on this node, at most.
    pub max_running: usize,
    /// A session still running after this long is ended by the node.
    pub session_cap_ms: u64,
    /// A timer shorter than this fires after this long: a timer of zero is not a loop.
    pub timer_floor_ms: u64,
    /// After a session of an agent is over, its next one does not open before this long has
    /// passed, whatever fired. Only a person's event skips it.
    pub rest_ms: u64,
    /// Step 4: slots kept for a wake a person caused: an agent's own wakes use at most
    /// `max_running` less this many, so that a person never waits behind the swarm.
    pub person_slots: usize,
}

impl Default for Config {
    /// Chosen so that an agent that is confused costs little: at most a session every half
    /// minute for each agent, and a timer never under a minute.
    fn default() -> Config {
        Config { window_ms: 2_000, jitter_ms: 1_000, max_running: 8, session_cap_ms: 30 * 60 * 1_000, timer_floor_ms: 60_000, rest_ms: 30_000, person_slots: 1 }
    }
}

/// Something that wakes an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The agent was created and has never run.
    Spawn,
    /// An event matched one of its subscriptions. `person` when a person wrote it.
    Event { id: String, person: bool },
    /// A subscription with a timer: when it was armed, in wall milliseconds, and how long
    /// after that it asked to be woken. Step 5b: of a subscription with a count, how many of
    /// how many had arrived.
    Timer { sub: String, armed: u64, after: u64, counted: Option<(u64, u64)> },
    /// Step 5b: a subscription with a count saw that many distinct events match it.
    Count { sub: String, n: u64 },
    /// Step 6b: this node refused a claim the agent wrote. Ordinary: not a person's, so it
    /// waits out the window and the rest, and takes no slot kept for a person.
    Refused { claim: String },
    /// Step 6c: this node admitted a claim the agent wrote. Ordinary, as a refusal.
    Admitted { claim: String },
    /// Step 6g: a session of an agent this agent spawned ended abnormally (`failed` or `capped`).
    /// Ordinary: batches across multiple children and respects rest/window.
    ChildFailed { agent: String, wake: String, how: String },
    /// 0.2.4: the node stopped while this session ran, and no session took its work up since.
    /// Ordinary, whoever caused the session: it passes the budget and the rest like any other.
    CutOff { wake: String },
}

impl Trigger {
    /// The moment a timer runs out: what it asked for, and never less than the floor.
    pub fn at(&self, config: &Config) -> Option<u64> {
        match self {
            Trigger::Timer { armed, after, .. } => Some(armed.saturating_add((*after).max(config.timer_floor_ms))),
            _ => None,
        }
    }
    /// Has it happened yet? Only a timer can lie in the future.
    pub fn fired(&self, now: u64, config: &Config) -> bool {
        self.at(config).is_none_or(|at| at <= now)
    }
    /// A person's steer never sits in the batching window, and a timer names its own moment.
    fn immediate(&self) -> bool {
        matches!(self, Trigger::Event { person: true, .. } | Trigger::Timer { .. })
    }
    fn by_a_person(&self) -> bool {
        matches!(self, Trigger::Event { person: true, .. })
    }
}

/// An agent that is not running, as the planner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// The id of the agent's record.
    pub agent: String,
    pub triggers: Vec<Trigger>,
    /// When its wake is due, if one was scheduled already.
    pub due: Option<u64>,
    /// When its last session was over, if it had one.
    pub rested: Option<u64>,
    /// The node will not try to open it before this: its body failed to open, and the node
    /// backs off.
    pub held_until: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Wakes to schedule or to move: agent, and when it is due.
    pub schedule: Vec<(String, u64)>,
    /// Agents whose scheduled wake no longer has a trigger.
    pub cancel: Vec<String>,
    /// Sessions to open now, in this order.
    pub start: Vec<String>,
    /// The next moment at which something becomes due without anything new happening.
    pub next: Option<u64>,
}

/// Step 4: a wake that is due, as the ranking sees it. Typed and read-only: a verified policy
/// can replace `rank` later without a rewrite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub agent: String,
    /// When it became due.
    pub at: u64,
    /// A person's event is among what caused it.
    pub person: bool,
    /// How many triggers wait for it.
    pub depth: usize,
}

/// Step 4: the order in which due wakes take free slots, smallest first: a person's first,
/// then the one due longest, then the one with more waiting, then by name so that the order
/// is total. Heat and the floor for ungated work come with marks and gates.
pub fn rank(due: &Due) -> (bool, u64, std::cmp::Reverse<usize>, String) {
    (!due.person, due.at, std::cmp::Reverse(due.depth), due.agent.clone())
}

/// How long after the window an agent's wake comes: fixed for an agent and a moment, and
/// spread evenly over `0..=max`.
pub fn jitter(agent: &str, since: u64, max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    let hash = blake3::hash(format!("jitter\0{agent}\0{since}").as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_le_bytes(first) % (max + 1)
}

/// Decide. An agent with a trigger that has fired gets a wake: at once for a person's event or
/// a timer, after the window and its jitter otherwise. Later triggers join a wake already
/// scheduled and never move it later. No wake comes sooner than the rest after the agent's last
/// session, unless a person's event is among its triggers, and none sooner than the node holds
/// it back for. Due wakes take free sessions in the order of `rank`: a person's first, and
/// only a person's take the slots kept for people.
pub fn plan(now: u64, waiting: &[Waiting], running: usize, config: &Config) -> Plan {
    let mut plan = Plan::default();
    let mut due: Vec<Due> = Vec::new();
    let sooner = |next: &mut Option<u64>, at: u64| *next = Some(next.map_or(at, |n| n.min(at)));
    for w in waiting {
        for at in w.triggers.iter().filter_map(|t| t.at(config)) {
            if at > now {
                sooner(&mut plan.next, at);
            }
        }
        let fired: Vec<&Trigger> = w.triggers.iter().filter(|t| t.fired(now, config)).collect();
        if fired.is_empty() {
            if w.due.is_some() {
                plan.cancel.push(w.agent.clone());
            }
            continue;
        }
        let at_once = fired.iter().any(|t| t.immediate());
        let mut at = match w.due {
            Some(at) if at_once => at.min(now),
            Some(at) => at,
            None if at_once => now,
            None => now.saturating_add(config.window_ms).saturating_add(jitter(&w.agent, now, config.jitter_ms)),
        };
        if let Some(rested) = w.rested.filter(|_| !fired.iter().any(|t| t.by_a_person())) {
            at = at.max(rested.saturating_add(config.rest_ms));
        }
        at = at.max(w.held_until.unwrap_or(0));
        if w.due != Some(at) {
            plan.schedule.push((w.agent.clone(), at));
        }
        if at <= now {
            due.push(Due { agent: w.agent.clone(), at, person: fired.iter().any(|t| t.by_a_person()), depth: fired.len() });
        } else {
            sooner(&mut plan.next, at);
        }
    }
    due.sort_by_key(rank);
    // every slot for a person's wake; all but those kept for people for any other
    let mut free = config.max_running.saturating_sub(running);
    // never all of them: a node of one session still runs its agents
    let kept = config.person_slots.min(config.max_running.saturating_sub(1));
    let mut free_for_agents = config.max_running.saturating_sub(kept).saturating_sub(running);
    for d in due {
        if free == 0 {
            break;
        }
        if !d.person {
            if free_for_agents == 0 {
                continue;
            }
            free_for_agents -= 1;
        }
        free -= 1;
        free_for_agents = free_for_agents.min(free);
        plan.start.push(d.agent);
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config { window_ms: 100, jitter_ms: 50, max_running: 2, session_cap_ms: 1_000, timer_floor_ms: 0, rest_ms: 0, person_slots: 0 }
    }
    fn event(id: &str) -> Trigger {
        Trigger::Event { id: id.to_string(), person: false }
    }
    fn waiting(agent: &str, triggers: Vec<Trigger>, due: Option<u64>) -> Waiting {
        Waiting { agent: agent.to_string(), triggers, due, rested: None, held_until: None }
    }

    #[test]
    fn nothing_to_do_without_a_trigger() {
        let plan = plan(1_000, &[waiting("a", vec![], None)], 0, &config());
        assert_eq!(plan, Plan::default());
    }

    #[test]
    fn a_trigger_schedules_a_wake_after_the_window_and_the_jitter() {
        let p = plan(1_000, &[waiting("a", vec![event("e")], None)], 0, &config());
        let (agent, at) = p.schedule[0].clone();
        assert_eq!(agent, "a");
        assert!((1_100..=1_150).contains(&at));
        assert!(p.start.is_empty());
        assert_eq!(p.next, Some(at));
        // the same agent at the same moment always gets the same jitter
        assert_eq!(at, plan(1_000, &[waiting("a", vec![event("e")], None)], 0, &config()).schedule[0].1);
    }

    #[test]
    fn more_triggers_inside_the_window_do_not_move_the_wake() {
        let ten: Vec<Trigger> = (0..10).map(|i| event(&format!("e{i}"))).collect();
        let p = plan(1_050, &[waiting("a", ten.clone(), Some(1_120))], 0, &config());
        assert!(p.schedule.is_empty() && p.start.is_empty());
        let p = plan(1_120, &[waiting("a", ten, Some(1_120))], 0, &config());
        assert_eq!(p.start, ["a"]);
    }

    #[test]
    fn a_person_and_a_timer_do_not_wait_for_the_window() {
        let steer = Trigger::Event { id: "s".into(), person: true };
        let p = plan(1_000, &[waiting("a", vec![steer.clone()], None)], 0, &config());
        assert_eq!(p.schedule, [("a".to_string(), 1_000)]);
        assert_eq!(p.start, ["a"]);
        // a steer pulls a scheduled wake forward
        let p = plan(1_010, &[waiting("a", vec![event("e"), steer], Some(1_130))], 0, &config());
        assert_eq!(p.schedule, [("a".to_string(), 1_010)]);
        assert_eq!(p.start, ["a"]);
    }

    #[test]
    fn a_timer_wakes_at_its_time_and_not_before() {
        let timer = Trigger::Timer { sub: "s".into(), armed: 4_000, after: 1_000, counted: None };
        let before = plan(4_999, &[waiting("a", vec![timer.clone()], None)], 0, &config());
        assert!(before.start.is_empty() && before.schedule.is_empty());
        assert_eq!(before.next, Some(5_000));
        let at = plan(5_000, &[waiting("a", vec![timer], None)], 0, &config());
        assert_eq!(at.start, ["a"]);
    }

    #[test]
    fn a_timer_has_a_floor() {
        let floored = Config { timer_floor_ms: 500, ..config() };
        let zero = Trigger::Timer { sub: "s".into(), armed: 1_000, after: 0, counted: None };
        assert_eq!(zero.at(&floored), Some(1_500));
        assert!(plan(1_499, &[waiting("a", vec![zero.clone()], None)], 0, &floored).start.is_empty());
        assert_eq!(plan(1_500, &[waiting("a", vec![zero], None)], 0, &floored).start, ["a"]);
        // a timer longer than the floor is what it asked for
        assert_eq!(Trigger::Timer { sub: "s".into(), armed: 1_000, after: 9_000, counted: None }.at(&floored), Some(10_000));
    }

    #[test]
    fn an_agent_rests_between_sessions_unless_a_person_writes() {
        let resting = Config { rest_ms: 1_000, ..config() };
        let just_over = |triggers: Vec<Trigger>, now: u64| plan(now, &[Waiting { agent: "a".into(), triggers, due: None, rested: Some(5_000), held_until: None }], 0, &resting);
        // an event, a timer: not before the rest is over
        let p = just_over(vec![Trigger::Timer { sub: "s".into(), armed: 4_000, after: 0, counted: None }], 5_000);
        assert_eq!((p.schedule.clone(), p.start.is_empty(), p.next), (vec![("a".to_string(), 6_000)], true, Some(6_000)));
        let p = just_over(vec![event("e")], 5_000);
        assert_eq!(p.schedule, [("a".to_string(), 6_000)]);
        let scheduled = [Waiting { agent: "a".into(), triggers: vec![event("e")], due: Some(6_000), rested: Some(5_000), held_until: None }];
        assert!(plan(5_999, &scheduled, 0, &resting).start.is_empty());
        assert_eq!(plan(6_000, &scheduled, 0, &resting).start, ["a"]);
        // a person's event skips it
        assert_eq!(just_over(vec![Trigger::Event { id: "s".into(), person: true }], 5_000).start, ["a"]);
    }

    #[test]
    fn an_agent_the_node_holds_back_waits_even_for_a_person() {
        let held = |now: u64| plan(now, &[Waiting { agent: "a".into(), triggers: vec![Trigger::Event { id: "s".into(), person: true }], due: None, rested: None, held_until: Some(2_000) }], 0, &config());
        assert!(held(1_999).start.is_empty());
        assert_eq!(held(1_999).next, Some(2_000));
        assert_eq!(held(2_000).start, ["a"]);
    }

    #[test]
    fn sessions_are_capped_and_the_oldest_wake_goes_first() {
        let w = [waiting("a", vec![event("e")], Some(900)), waiting("b", vec![event("e")], Some(800)), waiting("c", vec![event("e")], Some(850))];
        assert_eq!(plan(1_000, &w, 0, &config()).start, ["b", "c"]);
        assert_eq!(plan(1_000, &w, 1, &config()).start, ["b"]);
        assert!(plan(1_000, &w, 2, &config()).start.is_empty());
    }

    #[test]
    fn jitter_spreads_agents_and_stays_in_bounds() {
        let all: Vec<u64> = (0..200).map(|i| jitter(&format!("agent{i}"), 7, 50)).collect();
        assert!(all.iter().all(|j| *j <= 50));
        assert!(all.iter().collect::<std::collections::HashSet<_>>().len() > 20);
        assert_eq!(jitter("a", 7, 0), 0);
    }

    // ---------------------------------------------------------------- priority (step 4)

    fn steer(id: &str) -> Trigger {
        Trigger::Event { id: id.to_string(), person: true }
    }

    #[test]
    fn when_slots_are_short_a_persons_wake_goes_before_older_ones() {
        let w = [waiting("a", vec![event("e")], Some(800)), waiting("b", vec![event("e")], Some(700)), waiting("p", vec![steer("s")], None)];
        assert_eq!(plan(1_000, &w, 1, &config()).start, ["p"]);
        assert_eq!(plan(1_000, &w, 0, &config()).start, ["p", "b"]);
    }

    #[test]
    fn among_equals_the_oldest_goes_first_and_then_the_one_with_more_waiting() {
        let w = [waiting("a", vec![event("e")], Some(900)), waiting("b", vec![event("1"), event("2"), event("3")], Some(900)), waiting("c", vec![event("e")], Some(800))];
        assert_eq!(plan(1_000, &w, 0, &config()).start, ["c", "b"]);
    }

    #[test]
    fn a_slot_kept_for_people_is_never_taken_by_an_agents_own_wake() {
        let kept = Config { max_running: 3, person_slots: 1, ..config() };
        let w = [waiting("a", vec![event("e")], Some(800)), waiting("b", vec![event("e")], Some(900))];
        assert_eq!(plan(1_000, &w, 0, &kept).start, ["a", "b"]);
        assert_eq!(plan(1_000, &w, 1, &kept).start, ["a"]);
        assert!(plan(1_000, &w, 2, &kept).start.is_empty(), "the last slot is a person's");
        let with_steer = [w[0].clone(), waiting("p", vec![steer("s")], None)];
        assert_eq!(plan(1_000, &with_steer, 2, &kept).start, ["p"]);
        assert!(plan(1_000, &with_steer, 3, &kept).start.is_empty(), "and no more than all of them");
        let one = Config { max_running: 1, person_slots: 1, ..config() };
        assert_eq!(plan(1_000, &w, 0, &one).start, ["a"], "a node of one session keeps nothing back");
    }

    #[test]
    fn rank_is_a_pure_order_over_what_is_due() {
        let due = |agent: &str, at: u64, person: bool, depth: usize| Due { agent: agent.to_string(), at, person, depth };
        let mut all = [due("x", 5, false, 1), due("y", 5, false, 4), due("z", 9, true, 1), due("w", 1, false, 1)];
        all.sort_by_key(rank);
        assert_eq!(all.iter().map(|d| d.agent.as_str()).collect::<Vec<_>>(), ["z", "w", "y", "x"]);
    }
}
