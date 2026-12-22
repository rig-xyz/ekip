//! A stateful run over the host side of a shared room: generated sequences of operations
//! (host posts, claims, guest posts, syncs, revokes, restarts, a crash between the writes of a
//! pass) against the real `HostBridge`, checked after every step against a small model.
//!
//! No new dependency: a seeded generator picks the operations, so a failing seed replays exactly.
//! A failure prints the seed and the operations so far; that list, as a plain test, is the replay.

use kernel::share::{HostBridge, InviteSpec, ShareMode, ShareOptions};
use kernel::{Cursor, Filter, Kernel, Rule, Setup};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ekip-order-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone, Debug)]
enum Op {
    HostPost,
    Claim,
    GuestPost(usize),
    Sync,
    SyncTwice,
    Revoke(usize),
    Restart,
    /// A pass whose final write fails (the state folder is read-only), then a restart.
    CrashAfterEmits,
}

const MAX_USES: u64 = 3;

struct World {
    host_dir: PathBuf,
    host_state: PathBuf,
    host: Kernel,
    bridge: HostBridge,
    invite: kernel::share::CreatedInvite,
    // model
    host_posts: Vec<String>,
    guests: Vec<(String, String)>, // (guest id, token)
    revoked: BTreeSet<usize>,
    accepted_posts: Vec<String>,
    refused_posts: Vec<String>,
    claims_ok: u64,
    counter: u64,
}

fn texts(k: &Kernel, who: &str, space: &str, tag_prefix: &str) -> BTreeMap<String, Vec<String>> {
    // tag value -> bodies carrying it
    let sess = k.session_as(who).unwrap();
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cursor = Cursor::default();
    loop {
        let (found, next) = sess
            .query(&Filter { spaces: vec![space.to_string()], ..Filter::default() }, &cursor, 200)
            .unwrap();
        if found.is_empty() {
            break;
        }
        for f in &found {
            for t in &f.event.tags {
                if t.starts_with(tag_prefix) {
                    let body = match &f.event.body {
                        kernel::Body::Text(t) => t.clone(),
                        _ => String::new(),
                    };
                    out.entry(t.clone()).or_default().push(body);
                }
            }
        }
        cursor = next;
    }
    out
}

impl World {
    fn new(seed: u64) -> Self {
        let root = temp_dir(&format!("s{seed}"));
        let host_dir = root.join("swarm");
        let host_state = root.join("state");
        std::fs::create_dir_all(&host_dir).unwrap();
        std::fs::create_dir_all(&host_state).unwrap();
        let host = Kernel::init_with(
            &host_dir,
            "alice",
            Setup { state: Some(host_state.clone()), ..Setup::default() },
        )
        .unwrap();
        let me = host.session_as("alice").unwrap();
        me.create_space("main", Rule::Open, None).unwrap();
        me.create_space("work", Rule::Open, None).unwrap();
        me.create_space("patches", Rule::Open, None).unwrap();
        let mut bridge =
            HostBridge::open_or_init(&host_dir, Some(host_state.clone()), "alice", ShareOptions::default())
                .unwrap();
        let invite = bridge
            .create_invite(InviteSpec {
                mode: ShareMode::Teammate,
                label: "g".into(),
                max_uses: Some(MAX_USES),
                expires_hours: 24,
                title: "t".into(),
                brief: "b".into(),
                repo_url: None,
            })
            .unwrap();
        World {
            host_dir,
            host_state,
            host,
            bridge,
            invite,
            host_posts: vec![],
            guests: vec![],
            revoked: BTreeSet::new(),
            accepted_posts: vec![],
            refused_posts: vec![],
            claims_ok: 0,
            counter: 0,
        }
    }

    fn restart(&mut self) {
        self.bridge = HostBridge::open_or_init(
            &self.host_dir,
            Some(self.host_state.clone()),
            "alice",
            ShareOptions::default(),
        )
        .unwrap();
    }

    fn room(&self) -> Kernel {
        Kernel::open_with(
            &self.host_state.join("share").join("room"),
            Setup { state: Some(self.host_state.join("share").join("room-state")), ..Setup::default() },
        )
        .unwrap()
    }

    fn apply(&mut self, op: &Op) {
        match op {
            Op::HostPost => {
                self.counter += 1;
                let text = format!("host-post-{}", self.counter);
                let me = self.host.session_as("alice").unwrap();
                let work = self.host.space_id("work").unwrap();
                me.emit(&work, text.as_str(), &[], &[], None, None).unwrap();
                self.host_posts.push(text);
            }
            Op::Claim => {
                let r = self.bridge.claim_invite(
                    &self.invite.invite_id,
                    &self.invite.secret,
                    Some(&format!("g{}", self.guests.len())),
                    None,
                );
                let should_work = self.claims_ok < MAX_USES && !self.revoked_invite();
                assert_eq!(r.is_ok(), should_work, "claim result vs model: {r:?}");
                if let Ok(reply) = r {
                    self.claims_ok += 1;
                    self.guests.push((reply.guest_id, reply.token));
                }
            }
            Op::GuestPost(i) => {
                let Some((_, token)) = self.guests.get(*i).cloned() else { return };
                self.counter += 1;
                let text = format!("guest-{i}-post-{}", self.counter);
                let r = self.bridge.mcp_post(&token, &text);
                if self.revoked.contains(i) {
                    assert!(r.is_err(), "a revoked guest's post was accepted");
                    self.refused_posts.push(text);
                } else {
                    r.unwrap();
                    self.accepted_posts.push(text);
                }
            }
            Op::Sync => {
                self.bridge.sync_once().unwrap();
            }
            Op::SyncTwice => {
                self.bridge.sync_once().unwrap();
                self.bridge.sync_once().unwrap();
            }
            Op::Revoke(i) => {
                let Some((gid, _)) = self.guests.get(*i).cloned() else { return };
                self.bridge.revoke(&gid).unwrap();
                self.revoked.insert(*i);
            }
            Op::Restart => self.restart(),
            Op::CrashAfterEmits => {
                use std::os::unix::fs::PermissionsExt;
                let share = self.host_state.join("share");
                let ro = std::fs::Permissions::from_mode(0o500);
                let rw = std::fs::Permissions::from_mode(0o700);
                std::fs::set_permissions(&share, ro).unwrap();
                let r = self.bridge.sync_once();
                std::fs::set_permissions(&share, rw).unwrap();
                let _ = r; // may fail at the save; that is the fault
                self.restart(); // the process died: nothing in memory survives
            }
        }
    }

    fn revoked_invite(&self) -> bool {
        false
    }

    /// Rules that hold after every step, even with a pass half done.
    fn check_always(&self, ctx: &str) {
        let room = self.room();
        let tasks = room_space(&room, "tasks");
        let mirrored = texts(&room, "room-host", &tasks, "host:");
        for (tag, bodies) in &mirrored {
            assert_eq!(bodies.len(), 1, "{ctx}: host post mirrored {} times ({tag})", bodies.len());
        }
        let work = self.host.space_id("work").unwrap();
        let notes = texts(&self.host, "alice", &work, "room:");
        for (tag, bodies) in &notes {
            assert_eq!(bodies.len(), 1, "{ctx}: guest note bridged {} times ({tag})", bodies.len());
        }
        for t in &self.refused_posts {
            assert!(
                !notes.values().flatten().any(|b| b == t),
                "{ctx}: refused post reached the host: {t}"
            );
        }
    }

    /// Rules that hold once a clean pass has run.
    fn check_settled(&mut self, ctx: &str) {
        self.bridge.sync_once().unwrap();
        self.check_always(ctx);
        let room = self.room();
        let tasks = room_space(&room, "tasks");
        let mirrored: Vec<String> =
            texts(&room, "room-host", &tasks, "host:").into_values().flatten().collect();
        for p in &self.host_posts {
            assert_eq!(mirrored.iter().filter(|b| *b == p).count(), 1, "{ctx}: host post {p} not mirrored exactly once");
        }
        let work = self.host.space_id("work").unwrap();
        let notes: Vec<String> =
            texts(&self.host, "alice", &work, "room:").into_values().flatten().collect();
        for p in &self.accepted_posts {
            assert_eq!(notes.iter().filter(|b| *b == p).count(), 1, "{ctx}: guest post {p} not on host exactly once");
        }
    }
}

fn room_space(room: &Kernel, name: &str) -> String {
    room.space_id(name).unwrap()
}

fn gen(rng: &mut Rng, with_crash: bool) -> Op {
    match rng.below(if with_crash { 24 } else { 22 }) {
        0..=4 => Op::HostPost,
        5..=6 => Op::Claim,
        7..=11 => Op::GuestPost(rng.below(MAX_USES) as usize),
        12..=14 => Op::Sync,
        15..=16 => Op::SyncTwice,
        17..=18 => Op::Revoke(rng.below(MAX_USES) as usize),
        19..=21 => Op::Restart,
        _ => Op::CrashAfterEmits,
    }
}

fn run(seed: u64, steps: usize, with_crash: bool) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut w = World::new(seed);
    let mut done: Vec<Op> = vec![];
    for step in 0..steps {
        let op = gen(&mut rng, with_crash);
        done.push(op.clone());
        let ctx = format!("seed {seed} step {step} ops {done:?}");
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            w.apply(&op);
            w.check_always(&ctx);
        }));
        if let Err(e) = res {
            let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            panic!("{ctx}\n{msg}");
        }
    }
    w.check_settled(&format!("seed {seed} settled ops {done:?}"));
}

#[test]
fn share_room_rules_hold_for_generated_orders_without_a_crash() {
    for seed in 1..=8 {
        run(seed, 18, false);
    }
}

/// Fails today: see `a_pass_that_dies_before_saving_mirrors_a_host_post_twice`.
#[test]
#[ignore = "known defect: a pass that dies after its emits and before its save repeats them"]
fn share_room_rules_hold_for_generated_orders_with_a_crash_between_writes() {
    for seed in 101..=116 {
        run(seed, 18, true);
    }
}

/// The shrunk sequence of the failure above: a host post, a pass that emits it into the room and
/// then fails to save its state, a restart, a clean pass. The post is in the room twice.
#[test]
#[ignore = "known defect: a pass that dies after its emits and before its save repeats them"]
fn a_pass_that_dies_before_saving_mirrors_a_host_post_twice() {
    let mut w = World::new(1);
    for op in [Op::HostPost, Op::CrashAfterEmits, Op::Sync] {
        w.apply(&op);
    }
    w.check_always("replay");
}

#[allow(dead_code)]
fn _unused(_: &Path) {}
