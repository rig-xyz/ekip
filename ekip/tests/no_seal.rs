//! 0.2.4: on a system that cannot seal a session, an agent that asks for a script agent is told at
//! once, and nothing is made.

mod common;
#[path = "common/world.rs"]
mod world;

use kernel::agent::Give;
use kernel::tools::{self, Host};
use kernel::What;
use serde_json::json;
use world::*;

#[test]
fn a_script_agent_is_refused_where_nothing_can_be_sealed() {
    let w = world("no-seal");
    let python = kernel::body::Interpreter { path: "/bin/sh".into(), read: vec![] };
    kernel::body::set_interpreters(&w.node.k.store, &[("python".to_string(), python)].into()).unwrap();
    let mut gives = w.on_board();
    gives.push(Give { scripts: true, ..Give::new(What::Spawn, None, false) });
    w.ada().spawn(Some("lead"), "", "stand-in", &gives, None).unwrap();
    let script = w.ada().emit(&w.board, "exit 0", &[], &[], None, None).unwrap().id;
    let lead = w.as_agent("lead");
    let has_body = |_: &str| true;
    let ask = |seals: bool| {
        let host = Host { peer_notices: false, has_body: &has_body, max_agents: 64, files: None, inspect: None, seals, narrowing: None };
        tools::run(&lead, &host, "spawn", json!({ "seed": "{}", "script": script, "interpreter": "python", "grants": [] }))
    };
    let agents = w.node.k.agents().unwrap().len();
    let why = ask(false).unwrap_err().to_string();
    assert!(why.contains("this system cannot seal one") && why.contains("Do its work yourself"), "{why}");
    assert_eq!(w.node.k.agents().unwrap().len(), agents);
    ask(true).unwrap();
    assert_eq!(w.node.k.agents().unwrap().len(), agents + 1);
}
