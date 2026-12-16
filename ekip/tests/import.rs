//! The importer, on a synthetic recording. The lines below are made up for this test and follow
//! the recorder's shape: one JSON object per line with `ts`, `session`, `agent`, `kind`.

mod common;

use common::*;
use kernel::import::import;
use kernel::{Body, Cursor, Filter, Item, Kernel, Origin};

const SESSION: &str = "0f0f0f0f-1111-2222-3333-444444444444";

fn record(ts: &str, agent: &str, kind: &str, rest: &str) -> String {
    let comma = if rest.is_empty() { "" } else { "," };
    format!("{{\"v\":1,\"ts\":\"2026-01-01T10:00:{ts}Z\",\"session\":\"{SESSION}\",\"agent\":\"{agent}\",\"kind\":\"{kind}\"{comma}{rest}}}")
}

/// A short session: the person asks, the main agent works and runs a subagent, the person asks
/// again. Lines are deliberately out of time order where the recorder writes them that way.
fn recording() -> String {
    let long = "z".repeat(5000);
    [
        record("00.000", "main", "session_start", "\"source\":\"startup\",\"cwd\":\"~/somewhere\""),
        record("01.000", "main", "human", "\"text\":\"please count the files\""),
        record("02.000", "main", "action", "\"tool\":\"Bash\",\"act\":[\"run\"],\"where\":[],\"ok\":true,\"tool_use_id\":\"t1\",\"ms\":12"),
        record("05.000", "sub1", "agent_start", "\"agent_type\":\"Explore\""),
        record("06.000", "sub1", "action", "\"agent_type\":\"Explore\",\"tool\":\"Read\",\"act\":[\"read\"],\"where\":[],\"ok\":true,\"tool_use_id\":\"t3\""),
        record("07.000", "sub1", "agent_stop", "\"agent_type\":\"Explore\""),
        record("07.500", "main", "action", "\"tool\":\"Agent\",\"act\":[\"delegate\"],\"where\":[],\"ok\":true,\"tool_use_id\":\"t2\",\"child\":\"sub1\""),
        record("08.000", "main", "mark", "\"mark\":\"test_pass\""),
        record("09.000", "main", "human", "\"text\":\"<task-notification>a report, not a person</task-notification>\""),
        record("10.000", "main", "human", "\"text\":\"now count the folders\""),
        record("11.000", "main", "turn_end", "\"reason\":null,\"transcript\":\"~/somewhere/t.jsonl\""),
        // read from the transcript afterwards, so later in the file with earlier times
        record("01.000", "main", "human", "\"src\":\"transcript\",\"text\":\"please count the files\""),
        record("01.500", "main", "step", &format!("\"tokens_out\":40,\"tokens_out_logged\":40,\"context\":900,\"model\":\"m\",\"say\":\"{long}\"")),
        record("02.000", "main", "action", "\"src\":\"transcript\",\"tool\":\"Bash\",\"act\":[\"run\"],\"where\":[],\"tool_use_id\":\"t1\""),
        record("05.500", "sub1", "human", "\"src\":\"transcript\",\"agent_type\":\"Explore\",\"text\":\"the brief its parent wrote\""),
        "this line is not JSON".to_string(),
        "[1, 2, 3]".to_string(),
        String::new(),
    ]
    .join("\n")
}

fn imported(name: &str) -> (std::path::PathBuf, Kernel, kernel::import::Report) {
    let dir = folder(name);
    let file = dir.join("recording.jsonl");
    std::fs::write(&file, recording()).unwrap();
    let k = Kernel::init(&dir, "ada").unwrap();
    let report = import(&k, &k.session_as("ada").unwrap(), &file, None).unwrap();
    (dir, k, report)
}

fn kind(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body).unwrap()["kind"].as_str().unwrap().to_string()
}

#[test]
fn a_recording_becomes_a_log_that_answers_questions_about_the_session() {
    let (dir, k, report) = imported("import");
    assert_eq!(report.space, format!("scope:{SESSION}"));
    assert_eq!((report.lines, report.unreadable, report.duplicates, report.emitted), (17, 2, 2, 13));
    assert_eq!((report.from_person, report.agents), (2, 2));
    assert!(k.rejected().unwrap().is_empty());
    let ada = k.session_as("ada").unwrap();
    let space = k.space_id(&report.space).unwrap();
    assert_eq!(space, report.space_id);

    // what did the person say, in order
    let said = all(&ada, &Filter { origin: Some(Origin::Person), ..within(&space) });
    let texts: Vec<String> = bodies(&said).iter().map(|b| serde_json::from_str::<serde_json::Value>(b).unwrap()["text"].as_str().unwrap().to_string()).collect();
    assert_eq!(texts, ["please count the files", "now count the folders"]);
    assert!(said.iter().all(|f| f.event.by == ada.id()));

    // everything else was written by an agent's own key and is internal
    let everything = all(&ada, &within(&space));
    assert_eq!(everything.len(), 13);
    let rest: Vec<&kernel::Found> = everything.iter().filter(|f| f.origin != Origin::Person).collect();
    assert!(rest.iter().all(|f| f.origin == Origin::Internal && !f.tainted && f.event.by != ada.id()));
    let writers: std::collections::HashSet<&str> = rest.iter().map(|f| f.event.by.as_str()).collect();
    assert_eq!(writers.len(), 2);

    // the merged order is the order of the recorded times, not of the lines in the file
    let read = |f: &kernel::Found| match &f.event.body {
        Body::Text(t) => t.clone(),
        Body::Blob(b) => match ada.fetch(&b.blob).unwrap() {
            Item::Blob(bytes) => String::from_utf8(bytes).unwrap(),
            Item::Event(_) => unreachable!(),
        },
    };
    let kinds: Vec<String> = everything.iter().map(|f| kind(&read(f))).collect();
    assert_eq!(
        kinds,
        ["session_start", "human", "step", "action", "agent_start", "human", "action", "agent_stop", "action", "mark", "human", "human", "turn_end"]
    );
    // a line too long to keep inline is a blob, and reads back as the recorder wrote it
    let step = everything.iter().find(|f| f.event.tags == ["step"]).unwrap();
    assert!(step.event.body.blob().is_some());
    assert!(recording().lines().any(|l| l == read(step)));
    // every body is a line of the recording, untouched
    for f in &everything {
        assert!(recording().lines().any(|l| l == read(f)));
    }

    // which events refer to this one: the first message is answered by the main agent's work
    // until the next message, and that next message points back at the last thing done
    let first = &said[0].event.id;
    let answers = all(&ada, &Filter { refs: Some(first.clone()), ..Filter::default() });
    let answer_kinds: Vec<String> = answers.iter().map(|f| kind(&read(f))).collect();
    assert_eq!(answer_kinds, ["step", "action", "action", "mark", "human"]);
    assert_eq!(answers.last().unwrap().origin, Origin::Internal, "the injected report is not the person");
    assert_eq!(said[1].event.refs.len(), 1);
    assert_eq!(kind(&read(everything.iter().find(|f| f.event.id == said[1].event.refs[0]).unwrap())), "human");

    // the call that ran the subagent refers to the subagent's first and last events
    let delegate = everything.iter().find(|f| f.event.tags.contains(&"tool:Agent".to_string())).unwrap();
    let start = everything.iter().find(|f| f.event.tags == ["agent_start"]).unwrap();
    let stop = everything.iter().find(|f| f.event.tags == ["agent_stop"]).unwrap();
    assert_eq!(delegate.event.refs, [first.clone(), start.event.id.clone(), stop.event.id.clone()]);
    // and the subagent's events refer to its start
    let under = all(&ada, &Filter { refs: Some(start.event.id.clone()), ..Filter::default() });
    assert_eq!(under.len(), 4, "the brief, the read, the stop, and the call that ran it");

    // tags carry the kind, the tool and the mark
    let count = |tag: &str| all(&ada, &Filter { tags: strings(&[tag]), ..within(&space) }).len();
    assert_eq!((count("action"), count("tool:Bash"), count("mark:test_pass"), count("human")), (3, 1, 1, 4));

    // paging through the session with a cursor gives the same events
    let (mut cursor, mut paged) = (Cursor::default(), Vec::new());
    loop {
        let (found, next) = ada.query(&within(&space), &cursor, 5).unwrap();
        if found.is_empty() {
            break;
        }
        paged.extend(found);
        cursor = next;
    }
    assert_eq!(paged, everything);

    // importing the same session again is refused instead of doubling it
    assert!(import(&k, &ada, &dir.join("recording.jsonl"), None).is_err());
    assert_eq!(all(&ada, &within(&space)).len(), 13);
}

#[test]
fn an_imported_log_rebuilds_to_the_same_index() {
    let (dir, k, _) = imported("import-rebuild");
    let dump = k.dump().unwrap();
    let index = k.store.index_path();
    drop(k);
    std::fs::remove_file(index).unwrap();
    let k = Kernel::open(&dir).unwrap();
    assert_eq!(k.dump().unwrap(), dump);
}

#[test]
fn import_needs_a_person() {
    let dir = folder("import-agent");
    let file = dir.join("recording.jsonl");
    std::fs::write(&file, recording()).unwrap();
    let k = Kernel::init(&dir, "ada").unwrap();
    let agent = k.session(kernel::Identity::generate());
    assert!(import(&k, &agent, &file, None).is_err(), "only a root holder can create the space");
    assert!(k.space_id(&format!("scope:{SESSION}")).is_err(), "and nothing is left behind");
}
