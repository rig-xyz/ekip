//! Teams (0.2.3): `ekip team add`, `ekip team stop`, `ekip teams`.
//!
//! A team is a starter folder added under a name. Its agents and spaces are named
//! `<team>.<name>` for people to read. What says that an agent is a role of a team is the post in
//! which the person's addition names it (`Mark`), written with the agents themselves; the rest is
//! what the log says each of them started. A folder that holds only a page of words is one lead
//! with that page as its seed.

use crate::starter::{self, AgentSpec, ApplyReport, LoadedStarter, Manifest, OrchestratorSpec, RawSeed};
use crate::{prompt, NAME, WORK_SPACE};
use kernel::agent::{label_ok, Agent, Sat, LABEL_RULE};
use kernel::body;
use kernel::node::UsedToday;
use kernel::usage::{Basis, DailyUsage};
use kernel::wake::{Config, Trigger};
use kernel::{Body, Cursor, Error, Filter, Found, Item, Kernel, Op, Origin, Result, Rule, Session, What, KERNEL_SPACE};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The index: `teams/` at the top of the repository, in the binary with its scripts.
const INDEX: &str = include_str!("../../teams/index.json");
macro_rules! files {
    ($($team:literal: $($file:literal)+;)+) => { &[$($(($team, $file, include_str!(concat!("../../teams/", $team, "/", $file)))),+),+] };
}
const FILES: &[(&str, &str, &str)] = files! {
    "build": "starter.json" "coordinator.md" "implementer.md" "verifier.md" "reviewer.md";
    "reviewer": "starter.json" "builder.md" "reviewer.md";
    "quality": "starter.json" "lead.md" "protocol.md" "survey.md" "paths.md" "review.md" "pulse.py";
    "hillclimb": "starter.json" "lead.md" "scoreboard.py";
    "fanout": "starter.json" "lead.md";
    "mesh": "starter.json" "interface.md" "core.md" "tests.md" "together.md";
    "debate": "starter.json" "for.md" "against.md";
    "content": "starter.json" "writer.md" "editor.md";
};

/// The tags of the post that says a person added a team, with `team:<name>`.
const ADDED: [&str; 2] = ["team", "added"];
/// How the last line of that post starts: what `export` needs of the folder and no record holds.
const FOLDER: &str = "\nFor `ekip team export`: ";
const LEAD: &str = "lead";
/// How the line starts that points a lead to what the person asks.
const ASKED: &str = "What the person asks of this team is";
const AGAIN: &str = "This team ran here before and was stopped. First read what is already in your spaces: go on from it, finish what was left unfinished, and do nothing twice.";

fn bad(why: impl Into<String>) -> Error {
    Error::Bad(why.into())
}

/// Each team of the index, on a line of its own.
fn index() -> String {
    let all: BTreeMap<String, String> = serde_json::from_str(INDEX).expect("the index is a list of names, each with a line");
    all.iter().map(|(name, what)| format!("  {name}: {what}\n")).collect()
}

/// A team read and checked, before anything is written.
pub struct Team {
    name: String,
    loaded: LoadedStarter,
    /// What the person asks of it. The first of its agents that leads is told, or else its first.
    words: String,
    /// What a person asked for on the command line: a role, and `body` or `body:model`.
    with: BTreeMap<String, String>,
    /// What the folder states that is the swarm's own to set.
    kept: Vec<&'static str>,
    /// The roles nobody named a body for.
    any: Vec<String>,
}

impl Team {
    /// A team by its name in the index, or by the path of a folder.
    pub fn find(given: &str, words: &[String], with: &[String], project: &Path) -> Result<Team> {
        let files: Vec<_> = FILES.iter().filter(|f| f.0 == given).collect();
        if files.is_empty() {
            let dir = std::fs::canonicalize(given).ok().filter(|d| d.is_dir()).ok_or_else(|| bad(format!("\"{given}\" is no folder here and no team of the index. The index:\n{}", index().trim_end())))?;
            let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            return Team::read(&name, &dir, words, with, project);
        }
        // the files of the index are read as any folder's are
        let dir = std::env::temp_dir().join(format!("{NAME}-team-{given}-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let team = files.iter().try_for_each(|(_, file, text)| std::fs::write(dir.join(file), text)).map_err(Error::from).and_then(|()| Team::read(given, &dir, words, with, project));
        let _ = std::fs::remove_dir_all(&dir);
        team
    }

    fn read(name: &str, dir: &Path, words: &[String], with: &[String], project: &Path) -> Result<Team> {
        if !label_ok(name) {
            return Err(bad(format!("a team is called what its folder is called, and \"{name}\" cannot name one: {LABEL_RULE}")));
        }
        let root = std::fs::canonicalize(dir)?;
        let mut manifest = match std::fs::read(root.join("starter.json")) {
            Ok(raw) => serde_json::from_slice(&raw).map_err(|e| bad(format!("{}: {e}", root.join("starter.json").display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => only_a_page(&root)?,
            Err(e) => return Err(e.into()),
        };
        let stated = [("budget", manifest.budget.is_some()), ("limits", manifest.limits.is_some()), ("tidy", manifest.tidy.is_some()), ("create_spaces", manifest.orchestrator.as_ref().is_some_and(|o| o.create_spaces.is_some()))];
        let kept = stated.into_iter().filter(|(_, stated)| *stated).map(|(name, _)| name).collect();
        let own: Vec<String> = manifest.spaces.iter().map(|s| s.name.clone()).collect();
        prefix(&mut manifest, name, &own, root.join("orchestrator.md").is_file())?;
        // a role with no body gets one when the team is added: here only that it needs one
        for a in manifest.agents.iter_mut().filter(|a| a.script.is_none() && a.body.is_none()) {
            a.body = Some(String::new());
        }
        let mut loaded = LoadedStarter::check(root, manifest, &std::fs::canonicalize(project)?)?;
        for seed in loaded.agent_seeds.values_mut() {
            *seed = seed.map(|text| own.iter().fold(text.to_string(), |t, s| t.replace(&format!("{{space_id:{s}}}"), &format!("{{space_id:{name}.{s}}}"))));
        }
        let agents = &loaded.manifest.agents;
        if agents.is_empty() {
            return Err(bad(format!("the team \"{name}\" has no agent")));
        }
        let with = with
            .iter()
            .map(|pair| {
                let (role, what) = pair.split_once('=').filter(|(_, what)| !what.is_empty()).ok_or_else(|| bad(format!("--with is <role>=<body> or <role>=<body>:<model>, and \"{pair}\" is not")))?;
                let agent = format!("{name}.{role}");
                match agents.iter().any(|a| a.name == agent && a.script.is_none()) {
                    true => Ok((agent, what.to_string())),
                    false => Err(bad(format!("the team \"{name}\" has no role \"{role}\" that runs on a model. Its roles: {}", agents.iter().map(|a| role_of(&a.name)).collect::<Vec<_>>().join(", ")))),
                }
            })
            .collect::<Result<_>>()?;
        Ok(Team { name: name.to_string(), loaded, words: words.join(" "), with, kept, any: Vec::new() })
    }

    /// Before a swarm is made for the team: has this machine what its scripts run on?
    pub fn check_new(&self, python: bool) -> Result<()> {
        self.loaded
            .check_watch_interpreters(|name| python && name == "python")
            .map_err(|why| bad(format!("{why}. Nothing was made. In this new folder, first `{NAME} up --make`, then that command, then add the team again")))
    }

    /// Add the team to the swarm in `folder`, its node running or not: all of it in one write.
    pub fn add(mut self, folder: &Path, who: Option<&str>) -> Result<()> {
        let k = Kernel::open(folder)?;
        let person = starter::resume_person(&k, who)?;
        let mut spaces = starter::builtin_spaces(&k);
        self.loaded.check_builtins_present(&spaces)?;
        self.loaded.check_watch_folders(&k.store.dir, &k.store.state)?;
        // the folder the swarm is in, wherever below it this was typed
        let project = k.store.dir.parent().unwrap_or(folder).to_path_buf();
        let fill = starter::fill_here(&k, &project, &spaces);
        let me = k.session_as(&person)?;
        let mut report = ApplyReport::default();
        let mut replaced = Vec::new();
        let (mut fell_back, mut added) = (Vec::new(), false);
        let before = Log::read(&k, &me)?;
        if !before.roles(&self.name).iter().any(|(_, a)| before.live.contains(&a.id)) {
            // before the write, and before a harness is opened: a script of the team needs its interpreter
            let declared = body::interpreters(&k.store)?;
            self.loaded.check_watch_interpreters(|name| declared.contains_key(name))?;
            // and a harness is asked whether it takes the model a role names
            fell_back = self.choose_bodies(&k, &project)?;
        }
        let done = starter::whole(&k, &mut report, |report| {
            let before = Log::read(&k, &me)?;
            let ran = before.roles(&self.name);
            if ran.iter().any(|(_, a)| before.live.contains(&a.id)) {
                return Ok(());
            }
            added = true;
            if let Some(a) = self.loaded.manifest.agents.iter().find(|a| k.store.has_any(&a.name) && !ran.iter().any(|(name, _)| *name == a.name)) {
                return Err(bad(format!("\"{}\" is here already and is no part of a team \"{}\": give the team's folder another name", a.name, self.name)));
            }
            self.loaded.check_seed_sizes(|raw| fill.apply(raw))?;
            if !ran.is_empty() {
                // stopped: the roles are made afresh under the names they had
                end(&k, &me, &before, &self.name)?;
                for (agent, _) in &ran {
                    replaced.push((agent.to_string(), k.store.load_agent_key(agent)?));
                    k.store.remove_agent_key(agent)?;
                }
                self.loaded.agent_seeds.values_mut().for_each(|seed| say(seed, "again", AGAIN));
            }
            let items = self.loaded.apply_spaces_and_items(&k, &person, &mut spaces, report)?;
            self.pass_on_words(&me, &spaces)?;
            self.loaded.apply_rest(&k, &person, &spaces, &items, |raw| fill.apply(raw), true, report)?;
            for a in self.loaded.manifest.agents.iter().filter(|_| !ran.is_empty()) {
                // what a role waits for may have been posted before the stop: it looks once
                if let Some(on) = &a.wakes_on {
                    let filter = Filter { spaces: vec![spaces[&on.space].clone()], tags: on.tags.clone(), ..Filter::default() };
                    k.session(k.store.load_agent_key(&a.name)?).subscribe_from(&filter, None, &Cursor::default())?;
                }
            }
            self.mark(&k, &me, &spaces, &items, report)?;
            for f in &fell_back {
                if let (Some(main), Ok(key)) = (spaces.get(prompt::FIRST_SPACE), k.store.load_agent_key(&f.agent)) {
                    me.emit(main, json!({ "role": role_of(&f.agent), "asked_model": f.asked, "used_model": f.used, "says": f.says(&self.name) }).to_string(), &[], &["team".into(), "fallback".into(), f.agent.clone(), format!("asked:{}", f.asked), format!("for:{}", key.id())], None, None)?;
                }
            }
            Ok(())
        });
        if done.is_err() {
            for (agent, key) in replaced.iter().filter(|(agent, _)| k.store.load_agent_key(agent).is_err()) {
                k.store.save_agent_key(agent, key)?;
            }
        }
        done?;
        if !added {
            println!("the team {} is running already: nothing was changed, and nothing was passed on to it", self.name);
            self.say_next(&person);
            return Ok(());
        }
        report.say_missing_checks();
        if let Some(what) = &self.loaded.manifest.description {
            println!("{}", prompt::for_terminal(what));
        }
        if !self.kept.is_empty() {
            println!("{}: left out, since the swarm's own are kept: {}", self.name, self.kept.join(", "));
        }
        for f in &fell_back {
            println!("{}", prompt::for_terminal(&f.says(&self.name)));
        }
        print(&[one(&k, &me, &Log::read(&k, &me)?, &self.name, &used_today(&k)?)?], &person);
        if !fell_back.is_empty() {
            println!("`{NAME} harness` says what a harness still needs. Once it is ready, stop the team and add it again");
        }
        self.say_next(&person);
        Ok(())
    }

    /// The first of its agents that leads, or else its first.
    fn lead(&self) -> &AgentSpec {
        let agents = &self.loaded.manifest.agents;
        agents.iter().find(|a| a.lead).unwrap_or(&agents[0])
    }

    /// What a person can type now, with the names as they are here.
    fn say_next(&self, person: &str) {
        println!("What the team has to say to you comes in #main, in the terminal where {NAME} runs. From another one, in this folder:");
        for (typed, does) in [("teams".to_string(), "who is doing what"), (format!("wake {} \"...\" --in main --as {person}", self.lead().name), "ask it for something"), (format!("team stop {}", self.name), "end it, and keep what it wrote")] {
            println!("  {NAME} {typed:<52} {does}");
        }
    }

    /// Post what the person asks in a space of the team that its lead reads, and point the lead to
    /// it: a seed has 4,096 bytes for everything, and a post holds a page.
    fn pass_on_words(&mut self, me: &Session<'_>, spaces: &BTreeMap<String, String>) -> Result<()> {
        if self.words.trim().is_empty() {
            return Ok(());
        }
        let lead = self.lead().clone();
        let place = lead.read.iter().find(|s| s.starts_with(&format!("{}.", self.name))).or(lead.read.first());
        let place = place.ok_or_else(|| bad(format!("{} reads no space, so your words cannot reach it", lead.name)))?;
        let post = me.emit(&spaces[place], self.words.as_str(), &[], &["asked".into()], None, None)?;
        // a long body is kept beside its post, and is fetched by its own hash
        let asked = post.body.blob().unwrap_or(&post.id);
        let seed = self.loaded.agent_seeds.get_mut(&lead.name).expect("every agent has a seed");
        say(seed, "asked", &format!("{ASKED} {asked}, posted in {place}. Before anything else, `fetch` it and read all of it."));
        Ok(())
    }

    /// Say in the main space that a person added this team, and which agents, items and watches it
    /// is. What no other record holds is said here too, for `export`: what the folder says of
    /// itself, the names of its items, what it watches, and which roles were left to run on anything.
    fn mark(&self, k: &Kernel, me: &Session<'_>, spaces: &BTreeMap<String, String>, items: &BTreeMap<String, String>, report: &ApplyReport) -> Result<()> {
        let names = &report.agents_spawned;
        let place = spaces.get(prompt::FIRST_SPACE).or_else(|| spaces.get(&self.loaded.manifest.spaces.first()?.name));
        let place = place.ok_or_else(|| bad("a team needs a space: this swarm has no main space and the folder declares none"))?;
        let keys: HashSet<String> = names.iter().map(|name| Ok(k.store.load_agent_key(name)?.id())).collect::<Result<_>>()?;
        let mut refs: Vec<String> = k.agents()?.into_iter().filter(|a| keys.contains(&a.key)).map(|a| a.id).collect();
        refs.extend(self.loaded.manifest.items.iter().map(|i| items[&i.file].clone()));
        let mut tags: Vec<String> = ADDED.map(String::from).into();
        tags.push(format!("team:{}", self.name));
        tags.extend(report.watch_keys.iter().map(|key| format!("watch:{key}")));
        let roles: Vec<&str> = names.iter().map(|name| role_of(name)).collect();
        let m = &self.loaded.manifest;
        let folder = json!({ "items": m.items.iter().map(|i| &i.file).collect::<Vec<_>>(), "watches": m.watches, "any": self.any });
        let says = format!("The team {} was added: {}.\n{}{FOLDER}{folder}", self.name, roles.join(", "), m.description.as_deref().unwrap_or_default());
        me.emit(place, says, &refs, &tags, None, None)?;
        Ok(())
    }

    /// Give each role the body and model asked for. When that is not ready here, it runs on the
    /// ready body whose harness the fewest other roles of the team are on.
    fn choose_bodies(&mut self, k: &Kernel, project: &Path) -> Result<Vec<FellBack>> {
        let all = body::bodies(&k.store)?;
        let mut heard: HashMap<(String, Option<String>), bool> = HashMap::new();
        // does a session open on it here, on the model named or else its entry's own?
        let mut opens = |body: &str, model: Option<&String>| -> Result<bool> {
            let Some(spec) = all.get(body).filter(|s| s.check_on_disk().is_ok()) else { return Ok(false) };
            if spec.acp.is_empty() {
                // a plain command has no model to choose: the node would never run it on one
                return Ok(model.is_none());
            }
            // a sealed one is not asked: it would need its sandbox, proxy and secrets
            if spec.profile(body::assumed_habitat(&k.store)) != body::Profile::Open {
                return Ok(true);
            }
            let what = (body.to_string(), model.or(spec.model.as_ref()).cloned());
            if let Some(said) = heard.get(&what) {
                return Ok(*said);
            }
            eprintln!("checking {}: a session is opened, and its model is sent nothing", prompt::for_terminal(&with_model(body, what.1.as_ref())));
            let habitat = body::Open::new("check", k.store.habitats().join(format!("check-{body}")), project.to_path_buf())?;
            let said = kernel::acp::takes_its_model(&spec.with_overrides(model.map(String::as_str), None).opened(), &habitat);
            heard.insert(what, said);
            Ok(said)
        };
        let agents = &mut self.loaded.manifest.agents;
        let mut wanting = Vec::new();
        for a in agents.iter_mut().filter(|a| a.script.is_none()) {
            if let Some(asked) = self.with.get(&a.name) {
                let (body, model) = asked.split_once(':').map_or((asked.as_str(), None), |(b, m)| (b, Some(m.to_string())));
                (a.body, a.model) = (Some(body.to_string()), model);
            }
            let asked = a.body.take().unwrap_or_default();
            if asked.is_empty() {
                self.any.push(a.name.clone());
            }
            let body = if asked.is_empty() && a.lead { "orchestrator".to_string() } else { asked.clone() };
            if opens(&body, a.model.as_ref())? {
                a.body = Some(body);
            } else {
                let model = a.model.take().map(|m| format!(":{m}")).unwrap_or_default();
                wanting.push((a.name.clone(), format!("{asked}{model}")));
            }
        }
        let mut out = Vec::new();
        if wanting.is_empty() {
            return Ok(out);
        }
        let (mut ready, mut shut) = (Vec::new(), String::new());
        for (name, spec) in &all {
            if opens(name, None)? {
                ready.push(name);
            } else if spec.check_on_disk().is_ok() && name != "orchestrator" {
                shut.push_str(&format!("\n{} is installed, and is signed out or does not take that model: sign in to {name}, then give this command again", with_model(name, spec.model.as_ref())));
            }
        }
        if ready.len() > 1 {
            ready.retain(|name| *name != "orchestrator");
        }
        for (agent, asked) in wanting {
            let on = |name: &str| agents.iter().filter(|a| a.body.as_ref().is_some_and(|b| harness(&all, b) == harness(&all, name))).count();
            let Some(used) = ready.iter().min_by_key(|name| on(name)).map(|name| name.to_string()) else {
                return Err(bad(format!("no harness is ready on this machine, so no agent can run, and nothing was changed: `{NAME} harness` says what each still needs{shut}")));
            };
            agents.iter_mut().find(|a| a.name == agent).expect("it is one of them").body = Some(used.clone());
            if !asked.is_empty() {
                out.push(FellBack { agent, asked, used: with_model(&used, all[&used].model.as_ref()) });
            }
        }
        Ok(out)
    }
}

/// What a body runs on. The orchestrator's is one of the same harnesses under another name.
fn harness(all: &BTreeMap<String, body::Spec>, name: &str) -> String {
    all.get(name).and_then(|s| s.harness).map_or(name.to_string(), |h| format!("{h:?}"))
}

/// A body and its model, as a person reads them.
fn with_model(body: &str, model: Option<&String>) -> String {
    model.filter(|m| *m != body).map_or(body.to_string(), |m| format!("{body} ({m})"))
}

/// A role that does not run on what was asked for.
struct FellBack {
    agent: String,
    asked: String,
    used: String,
}

impl FellBack {
    fn says(&self, team: &str) -> String {
        format!("team {team}: {} was asked to run on {}, which is not ready here, and runs on {} instead", role_of(&self.agent), self.asked, self.used)
    }
}

/// The manifest of a folder that holds one page and nothing else to go by.
fn only_a_page(root: &Path) -> Result<Manifest> {
    let mut pages: Vec<PathBuf> = std::fs::read_dir(root)?.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|e| e == "md" || e == "txt")).collect();
    let (Some(page), true) = (pages.pop(), pages.is_empty()) else {
        return Err(bad(format!("{} is not a team: it holds neither a starter.json nor just one page of words (.md or .txt)", root.display())));
    };
    let mut manifest: Manifest = serde_json::from_value(json!({ "spaces": [{ "name": "desk" }] }))?;
    manifest.orchestrator = Some(OrchestratorSpec { seed: page.file_name().map(|n| n.to_string_lossy().into_owned()), spaces: None, create_spaces: None });
    Ok(manifest)
}

/// Put the team's name before its agents and its own spaces, and turn a folder's orchestrator
/// into the team's own lead: the swarm's is never touched.
fn prefix(manifest: &mut Manifest, team: &str, own: &[String], page: bool) -> Result<()> {
    let named = |name: &str| format!("{team}.{name}");
    let place = |space: &mut String| {
        if own.contains(space) {
            *space = named(space);
        }
    };
    let lead = manifest.orchestrator.take();
    if let Some(seed) = lead.as_ref().and_then(|o| o.seed.clone()).or(page.then(|| "orchestrator.md".to_string())) {
        let mut spaces = vec![prompt::FIRST_SPACE.to_string(), WORK_SPACE.to_string()];
        spaces.extend(lead.and_then(|o| o.spaces).unwrap_or_else(|| own.to_vec()).into_iter().filter(|s| own.contains(s)));
        let lead: AgentSpec = serde_json::from_value(json!({ "name": LEAD, "seed": seed, "lead": true, "read": spaces, "write": spaces }))?;
        manifest.agents.insert(0, lead);
    }
    manifest.spaces.iter_mut().for_each(|s| s.name = named(&s.name));
    manifest.items.iter_mut().for_each(|i| place(&mut i.space));
    for w in &mut manifest.watches {
        place(&mut w.space);
        if !w.space.starts_with(&named("")) {
            // stopping the team stops the watches that write into its spaces
            return Err(bad(format!("the team \"{team}\" watches \"{}\" into \"{}\": a team's watch writes into a space of its own", w.what(), w.space)));
        }
    }
    for a in &mut manifest.agents {
        a.label = Some(format!("{team}-{}", a.label.as_ref().unwrap_or(&a.name)));
        a.name = named(&a.name);
        a.read.iter_mut().chain(&mut a.write).chain(a.wakes_on.as_mut().map(|w| &mut w.space)).for_each(place);
    }
    Ok(())
}

/// Add a paragraph to a seed: at the end of a page, or as a member of a seed that is JSON.
fn say(seed: &mut RawSeed, member: &str, text: &str) {
    match seed {
        RawSeed::Text(page) => *page = format!("{}\n\n{text}\n", page.trim_end()),
        RawSeed::Json(Value::Object(all)) => drop(all.insert(member.into(), text.into())),
        RawSeed::Json(_) => {}
    }
}

fn role_of(agent: &str) -> &str {
    agent.split_once('.').map_or(agent, |(_, role)| role)
}

/// What the latest addition of a team says it is.
struct Mark {
    /// The records of its roles.
    roles: HashSet<String>,
    /// The post, with those records and then its items in refs.
    post: Found,
    /// The names of the keys its watches write with.
    watches: HashSet<String>,
}

/// What the log says of teams and agents, read once.
struct Log {
    marks: BTreeMap<String, Mark>,
    /// Every agent there ever was, each after the one that started it.
    ever: Vec<Agent>,
    /// The records of those that were not undone.
    live: HashSet<String>,
    /// The name of each agent's key on this node.
    names: HashMap<String, String>,
}

impl Log {
    fn read(k: &Kernel, me: &Session<'_>) -> Result<Log> {
        let names: HashMap<String, String> = k.store.agent_keys()?.into_iter().map(|(name, key)| (key, name)).collect();
        // a person's own words only: an agent cannot make a team of another agent
        let filter = Filter { tags: ADDED.map(String::from).into(), origin: Some(Origin::Person), ..Filter::default() };
        let (mut marks, ever, mut named) = (BTreeMap::new(), k.agents_ever()?, HashSet::new());
        for post in me.query(&filter, &Cursor::default(), 10_000)?.0 {
            let tagged = |what: &str| post.event.tags.iter().filter_map(|t| t.strip_prefix(what)).map(String::from).collect::<HashSet<_>>();
            for team in tagged("team:") {
                let named_so = |a: &Agent| names.get(&a.key).is_some_and(|n| n.starts_with(&format!("{team}."))) && a.label.as_ref().is_some_and(|l| l.starts_with(&format!("{team}-")));
                let of_it = |a: &&Agent| post.event.refs.contains(&a.id) && named_so(a);
                let roles: HashSet<String> = ever.iter().filter(of_it).map(|a| a.id.clone()).collect();
                // an addition makes its agents and names them in one write: a post that names none of
                // the team's, or some that a post before it named, is a person's own
                if !roles.is_empty() && roles.is_disjoint(&named) {
                    named.extend(roles.clone());
                    marks.insert(team, Mark { roles, watches: tagged("watch:"), post: post.clone() });
                }
            }
        }
        Ok(Log { marks, ever, live: k.agents()?.into_iter().map(|a| a.id).collect(), names })
    }
    /// The roles of a team, running or not, by the names of their keys.
    fn roles(&self, team: &str) -> Vec<(&str, &Agent)> {
        let Some(mark) = self.marks.get(team) else { return Vec::new() };
        self.ever.iter().filter(|a| mark.roles.contains(&a.id)).filter_map(|a| Some((self.names.get(&a.key)?.as_str(), a))).collect()
    }
    fn has(&self, team: &str) -> Result<()> {
        match self.roles(team).is_empty() {
            true => Err(bad(format!("there is no team \"{team}\" here (there is: {})", self.teams().join(", ")))),
            false => Ok(()),
        }
    }
    fn teams(&self) -> Vec<&str> {
        self.marks.keys().map(String::as_str).filter(|team| !self.roles(team).is_empty()).collect()
    }
    /// The roles, everything they started, and everything that started, that still runs.
    fn running(&self, team: &str) -> Vec<&Agent> {
        let roles = self.roles(team).iter().map(|(_, a)| a.key.as_str()).collect();
        self.started_by(roles).into_iter().filter(|a| self.live.contains(&a.id)).collect()
    }
    /// The agents with these keys and every one that came of them, finished or not.
    fn started_by<'a>(&'a self, mut keys: HashSet<&'a str>) -> Vec<&'a Agent> {
        for a in &self.ever {
            if keys.contains(a.by.as_str()) {
                keys.insert(&a.key);
            }
        }
        self.ever.iter().filter(|a| keys.contains(a.key.as_str())).collect()
    }
}

/// End what a team runs, inside a write. An undone agent is not woken, its open session is ended
/// by the node, and what it subscribed to and was waiting for goes with it.
fn end(k: &Kernel, me: &Session<'_>, log: &Log, team: &str) -> Result<usize> {
    let running = log.running(team);
    running.iter().try_for_each(|agent| me.undo(&agent.id).map(drop))?;
    // a team's watch writes into a space of its own, whatever a mark says
    let own: HashSet<String> = kernel::views::Names::of(k, true)?.all_spaces().into_iter().filter(|(_, name)| name.starts_with(&format!("{team}."))).map(|(id, _)| id).collect();
    let not_its = |key: &String, space: &String| !(log.marks[team].watches.contains(key) && own.contains(space));
    let (mut folders, mut commands) = (kernel::watch::watches(&k.store.state)?, kernel::watch::cmd_watches(&k.store.state)?);
    folders.retain(|w| not_its(&w.key, &w.space));
    commands.retain(|w| not_its(&w.key, &w.space));
    kernel::watch::set_watches(&k.store.state, &folders)?;
    kernel::watch::set_cmd_watches(&k.store.state, &commands)?;
    Ok(running.len())
}

pub fn stop(k: &Kernel, who: Option<&str>, team: &str) -> Result<()> {
    let me = k.session_as(&starter::resume_person(k, who)?)?;
    let ended = k.batch(|| {
        let log = Log::read(k, &me)?;
        log.has(team)?;
        end(k, &me, &log, team)
    })?;
    match ended {
        0 => println!("the team {team} is stopped already: `{NAME} team add` brings it back"),
        _ => println!("the team {team} is stopped, and so is everything it started: a session that is open ends within moments. What it wrote stays, and `{NAME} team add` with its name or folder has it go on from there"),
    }
    Ok(())
}

/// What an agent waits for, as a person says it, each thing once.
fn waits(k: &Kernel, a: &Agent, names: &HashMap<String, String>) -> Result<String> {
    let mention = kernel::lens::mention(&a.key);
    let mut said: Vec<String> = Vec::new();
    for sub in k.live_subs(&a.key)? {
        let mut what = match &sub.filter {
            None if sub.repeat => "its schedule".to_string(),
            None => "its timer".to_string(),
            Some(f) => {
                let looks = kernel::watch::cmd_watches(&k.store.state)?.iter().find(|w| f.spaces.contains(&w.space)).map(|w| w.every_ms);
                let post = match f.tags.as_slice() {
                    [] => "any post".to_string(),
                    [tag] if *tag == mention => "a mention of it".to_string(),
                    [tag] if tag == "cmd" && looks.is_some() => format!("news from its script (it looks every {} seconds)", looks.unwrap_or_default() / 1000),
                    tags => format!("a post tagged {}", tags.join(" and ")),
                };
                let places: Vec<&str> = f.spaces.iter().map(|id| names.get(id).map_or("a space that is gone", String::as_str)).collect();
                let place = if places.is_empty() { String::new() } else { format!(" in {}", places.join(" or ")) };
                let rest = if f.by.is_empty() && f.refs.is_none() && f.origin.is_none() && f.tainted.is_none() { "" } else { " of the kind it named" };
                format!("{post}{rest}{place}")
            }
        };
        if let Some(n) = sub.count.filter(|n| *n > 1) {
            what = format!("{what}, {n} times");
        }
        if sub.filter.is_some() && sub.timer.is_some() {
            what.push_str(", or its timer");
        }
        if !said.contains(&what) {
            said.push(what);
        }
    }
    Ok(if said.is_empty() { "a word from you".to_string() } else { said.join(", or ") })
}

fn fallbacks(me: &Session<'_>) -> Result<Vec<Found>> {
    Ok(me.query(&Filter { tags: vec!["team".into(), "fallback".into()], origin: Some(Origin::Person), ..Filter::default() }, &Cursor::default(), 10_000)?.0)
}

/// What was asked for a role that runs on something else, as `body`, `body:model` or `:model`.
fn asked_of<'a>(fallbacks: &'a [Found], key: &str) -> Option<&'a str> {
    let notice = fallbacks.iter().find(|f| f.event.tags.contains(&format!("for:{key}")))?;
    notice.event.tags.iter().find_map(|t| t.strip_prefix("asked:"))
}

/// What the sessions of some agents used, and how many of them are open and so not in it. An
/// addition makes its agents afresh, so for a team this is what it used since it was last added.
/// A script runs no model and has nothing to count, as in the day's budget.
fn spend(sessions: &[Sat], agents: &[&Agent]) -> (DailyUsage, u64) {
    let mine: HashSet<&str> = agents.iter().filter(|a| a.script.is_none()).map(|a| a.id.as_str()).collect();
    let (mut tokens, mut open) = (DailyUsage::default(), 0);
    for sat in sessions.iter().filter(|s| mine.contains(s.agent.as_str())) {
        match sat.how {
            Some(_) => tokens.add(&sat.usage),
            None => open += 1,
        }
    }
    (tokens, open)
}

/// The same in words, on the basis of `ekip budget` but without what that adds for a session that
/// reported nothing: those are counted apart. Empty when no session was opened.
fn spend_words(tokens: &DailyUsage, open: u64, basis: Basis) -> String {
    let silent = tokens.unreported_sessions;
    if tokens.sessions + open == 0 {
        return String::new();
    }
    let mut said = match tokens.sessions - silent {
        0 => "no tokens reported yet".to_string(),
        _ => format!("{} tokens{}", short(tokens.charged(basis) - tokens.allowance), if tokens.estimated_context > 0 { " including estimated context" } else { "" }),
    };
    let plural = |n: u64| if n == 1 { "session" } else { "sessions" };
    match (open, silent) {
        (0, 0) => {}
        (_, 0) => said.push_str(&format!(" ({open} {} still open)", plural(open))),
        (0, _) => said.push_str(&format!(" ({silent} {} reported nothing)", plural(silent))),
        _ => said.push_str(&format!(" ({open} {} still open, {silent} reported nothing)", plural(open))),
    }
    said
}

/// The day so far, read once for a whole list, in what the node that runs here counts the budget in,
/// or, when none runs, in what was asked for. With it, the figure the budget is held against: none when
/// that node does not say what it counts in, or an open session's figure cannot be added.
fn used_today(k: &Kernel) -> Result<(UsedToday, Option<u64>)> {
    let basis = k.store.served_basis();
    let day = UsedToday::read(k, kernel::kernel::wall_clock(), basis.unwrap_or(k.budget_basis))?;
    let used = day.all().filter(|_| basis.is_some() || !k.store.is_served());
    Ok((day, used))
}

/// One team, as `ekip teams --json` prints it.
fn one(k: &Kernel, me: &Session<'_>, log: &Log, team: &str, (day, used): &(UsedToday, Option<u64>)) -> Result<Value> {
    let bodies = body::bodies(&k.store)?;
    let names: HashMap<String, String> = kernel::views::Names::of(k, true)?.all_spaces().into_iter().collect();
    let fallbacks = fallbacks(me)?;
    let (sessions, now) = (&day.sessions, kernel::kernel::wall_clock());
    let budget = k.budget()?;
    let spent = budget.zip(*used).filter(|(per_day, used)| used >= per_day);
    // as the node decides it: a reason to wake that has come, and none of them from a person. None:
    // it would be held if the budget is spent, and whether it is cannot be told
    let held = |a: &Agent| -> Result<Option<bool>> {
        if budget.is_none() || (used.is_some() && spent.is_none()) || a.script.is_some() || k.needs_review(sessions, &a.id, &a.key)? {
            return Ok(Some(false));
        }
        let mut fired = k.triggers_of(a, &a.key)?;
        fired.retain(|t| t.fired(now, &Config::default()));
        let waits = !fired.is_empty() && !fired.iter().any(|t| matches!(t, Trigger::Event { person: true, .. }));
        Ok(if waits { used.map(|_| true) } else { Some(false) })
    };
    let last: HashMap<String, &Sat> = sessions.iter().map(|sat| (sat.agent.clone(), sat)).collect();
    let mut roles = Vec::new();
    for (name, a) in log.roles(team) {
        let model = a.model.clone().or_else(|| bodies.get(&a.body)?.model.clone()).unwrap_or_else(|| a.body.clone());
        let asked = asked_of(&fallbacks, &a.key).unwrap_or(&model).to_string();
        let last = last.get(&a.id).copied();
        let why = last.map(|sat| k.why_failed(sat, &a.key)).transpose()?.flatten();
        let (tokens, open) = spend(sessions, &log.started_by(HashSet::from([a.key.as_str()])));
        let idle = log.live.contains(&a.id) && last.is_none_or(|sat| sat.how.is_some());
        let held = if idle { held(a)? } else { Some(false) };
        let (state, waiting_for) = match last {
            _ if !log.live.contains(&a.id) => ("stopped", None),
            Some(sat) if sat.how.is_none() => ("working", None),
            _ if held == Some(true) => (if why.is_some() { "failed" } else { "waiting" }, Some("the day's budget, which is spent".to_string())),
            Some(_) if why.is_some() => ("failed", Some(waits(k, a, &names)?)),
            Some(_) if k.triggers_of(a, &a.key)?.iter().any(|t| matches!(t, Trigger::CutOff { .. })) => ("waiting", Some(match k.needs_review(sessions, &a.id, &a.key)? {
                true => "a word from you: it was cut off too many times in a row".to_string(),
                false => format!("{NAME} to start it again on the work it was cut off from"),
            })),
            None if k.triggers_of(a, &a.key)?.contains(&Trigger::Spawn) => ("starting", Some("its first session".to_string())),
            _ => ("waiting", Some(waits(k, a, &names)?)),
        };
        let why = why.filter(|_| state == "failed");
        let said = last.filter(|_| why.is_some()).map(|sat| k.failed_with(sat)).transpose()?.flatten();
        roles.push(json!({ "role": role_of(name), "agent": name, "body": a.body, "model": model, "asked_model": asked, "state": state, "why": why, "said": said, "waiting_for": waiting_for, "held_by_budget": held, "tokens": tokens, "open_sessions": open, "spent": spend_words(&tokens, open, k.budget_basis) }));
    }
    // roles that share a model are not the separate pairs of eyes their names promise
    let runs = |r: &Value| {
        let body = r["body"].as_str().unwrap_or_default();
        (harness(&bodies, body), r["model"].as_str().filter(|m| *m != body).map(String::from))
    };
    for at in 1..roles.len() {
        let same = |r: &&Value| r["state"] != "stopped" && runs(r) == runs(&roles[at]);
        // for a reviewer, what matters first is the one whose work it reads
        let wrote = roles[..at].iter().filter(same).find(|r| r["role"] == "builder" || r["role"] == "implementer");
        if let Some(other) = wrote.or(roles[..at].iter().find(same)).map(|r| r["role"].clone()) {
            roles[at]["same_model_as"] = other;
        }
    }
    let live = roles.iter().filter(|r| r["state"] != "stopped").count();
    let (tokens, open) = spend(sessions, &log.started_by(log.roles(team).iter().map(|(_, a)| a.key.as_str()).collect()));
    let said = spend_words(&tokens, open, k.budget_basis);
    let spent = spent.filter(|_| live > 0).map(|(per_day, used)| json!({ "used": used, "per_day": per_day, "basis": day.basis }));
    Ok(json!({ "team": team, "tokens": tokens, "open_sessions": open, "spent": said, "budget_spent": spent, "state": if live > 0 { "running" } else { "stopped" }, "helpers": log.running(team).len() - live, "roles": roles }))
}

/// A count of tokens as a person reads it.
fn short(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}k", n / 1_000),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

fn print(teams: &[Value], person: &str) {
    let text = |v: &Value| prompt::for_terminal(v.as_str().unwrap_or_default());
    for t in teams {
        let helpers = t["helpers"].as_u64().filter(|n| *n > 0).map(|n| format!(", with {n} helpers")).unwrap_or_default();
        let spent = |v: &Value, when: &str| v["spent"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" · {s}{when}")).unwrap_or_default();
        println!("{}: {}{helpers}{}", text(&t["team"]), text(&t["state"]), spent(t, ", since it was added"));
        for r in t["roles"].as_array().into_iter().flatten() {
            let asked = if r["asked_model"] == r["model"] { String::new() } else { format!(", asked for {}", text(&r["asked_model"])) };
            let same = match (r["role"].as_str(), r["same_model_as"].as_str()) {
                (_, None) => String::new(),
                (Some("reviewer"), Some(other @ ("builder" | "implementer"))) => format!(", the {other}'s own model: not an independent review"),
                (_, Some(other)) => format!(", the same as {}", prompt::for_terminal(other)),
            };
            let waits = match (r["why"].as_str(), r["waiting_for"].as_str()) {
                (_, None) => String::new(),
                (None, Some(waits)) => format!(": {}", prompt::for_terminal(waits)),
                (Some(why), Some(waits)) => {
                    let said = r["said"].as_str().map_or(format!("The terminal where {NAME} runs says more"), |said| format!("It said: \"{}\"", prompt::for_terminal(said).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(400).collect::<String>()));
                    format!(": {}. {said}. It now waits for {}", prompt::for_terminal(why), prompt::for_terminal(waits))
                }
            };
            println!("  {:<12} {}{asked}{same} · {}{waits}{}", text(&r["role"]), with_model(&text(&r["body"]), Some(&text(&r["model"]))), text(&r["state"]), spent(r, ""));
        }
        if let (Some(used), Some(per_day)) = (t["budget_spent"]["used"].as_u64(), t["budget_spent"]["per_day"].as_u64()) {
            let units = t["budget_spent"]["basis"].as_str().filter(|b| *b != "total").map(|b| format!(" {b} tokens")).unwrap_or_default();
            let more = used.max(per_day).saturating_mul(2).div_ceil(1_000_000).max(1);
            println!("  The day's token budget is spent ({} of {}{units}). To raise it, run `{NAME} budget {more}M/day --as {person}`. Automatic model sessions can resume when budget is available if nothing else blocks them.", short(used), short(per_day));
        }
        if t["roles"].as_array().into_iter().flatten().any(|r| r["held_by_budget"].is_null()) {
            println!("  Whether the day's token budget holds a role back is not known: {NAME} here cannot tell what every session is counted in, as with one before 0.2.4 running.");
        }
    }
}

/// What a person can choose from, where no team is.
pub fn none() {
    print!("no team is here. To add one: `{NAME} team add <name> \"what you want\"`, or the path of a folder in place of a name. The index:\n{}", index());
}

pub fn list(k: &Kernel, as_json: bool) -> Result<()> {
    let person = starter::resume_person(k, None)?;
    let me = k.session_as(&person)?;
    let log = Log::read(k, &me)?;
    let day = used_today(k)?;
    let teams = log.teams().iter().map(|team| one(k, &me, &log, team, &day)).collect::<Result<Vec<_>>>()?;
    match as_json {
        true => println!("{}", crate::terminal_json(&serde_json::to_string_pretty(&teams)?)),
        false if teams.is_empty() => none(),
        false => print(&teams, &person),
    }
    if !as_json && !teams.is_empty() && !k.store.is_served() {
        println!("{NAME} is not running here, so none of them does anything until `{NAME} up`");
    }
    Ok(())
}

/// Write a team, running or stopped, as a folder that gives the same team again: what it was made
/// of, as the log has it, and nothing of what its agents did.
pub fn export(k: &Kernel, who: Option<&str>, team: &str, folder: &Path) -> Result<()> {
    let me = k.session_as(&starter::resume_person(k, who)?)?;
    let log = Log::read(k, &me)?;
    log.has(team)?;
    if !folder.file_name().is_some_and(|n| label_ok(&n.to_string_lossy())) {
        return Err(bad(format!("a team is called what its folder is called, and \"{}\" cannot name one: {LABEL_RULE}", folder.display())));
    }
    if std::fs::read_dir(folder).map_or(folder.exists(), |mut all| all.next().is_some()) {
        return Err(bad(format!("{} is there already: name a new folder", folder.display())));
    }
    let builtin = starter::builtin_spaces(k);
    let fill = starter::fill_here(k, k.store.dir.parent().unwrap_or(folder), &builtin);
    let mut places: HashMap<String, String> = builtin.into_iter().map(|(name, id)| (id, name)).collect();
    let gates: HashMap<String, String> = k.gates()?.into_iter().map(|g| (g.space, g.check)).collect();
    let names: HashMap<String, String> = kernel::views::Names::of(k, true)?.all_spaces().into_iter().collect();
    let mark = &log.marks[team];
    let (mut spaces, mut own, mut grants, mut left) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    // what a person wrote in the kernel's space: few records, whatever the agents did. The mark is the
    // last thing an addition writes of a team, so what comes after it is not the folder's
    let by_people = Filter { spaces: vec![KERNEL_SPACE.into()], origin: Some(Origin::Person), ..Filter::default() };
    for f in me.query(&by_people, &Cursor::default(), 10_000)?.0 {
        let later = f.event.at > mark.post.event.at;
        match serde_json::from_str(&body_of(&me, &f)?)? {
            Op::Space { name, .. } if later && name.starts_with(&format!("{team}.")) => left.push(format!("a later space was left out ({name})")),
            Op::Grant { to, what, space, .. } if later => {
                if let Some((name, _)) = log.roles(team).iter().find(|(_, a)| a.key == to) {
                    let on = space.map(|id| format!(" on {}", names.get(&id).unwrap_or(&id))).unwrap_or_default();
                    left.push(format!("a later grant was left out ({}{on}, to {})", what.as_str(), role_of(name)));
                }
            }
            Op::Space { name, rule, .. } => {
                if let Some(name) = name.strip_prefix(&format!("{team}.")) {
                    let check = gates.get(&f.event.id);
                    let rule = if check.is_some() { json!("gated") } else if rule == Rule::Private { json!("private") } else { Value::Null };
                    spaces.push(entry(json!({ "name": name, "rule": rule, "check": check })));
                    own.push((f.event.id.clone(), name.to_string()));
                    places.insert(f.event.id, name.to_string());
                }
            }
            Op::Grant { to, what, space, pass, .. } => grants.push((to, what, space, pass)),
            _ => {}
        }
    }
    let says = body_of(&me, &mark.post)?;
    let folder_was = says.split_once('\n').and_then(|(_, says)| says.rsplit_once(FOLDER)).and_then(|(what, rest)| Some((what, serde_json::from_str::<Value>(rest).ok()?)));
    let (what, mut was) = folder_was.ok_or_else(|| bad(format!("the team \"{team}\" was added by an earlier build of {NAME}, which did not write down what an export needs, and nothing was written: `{NAME} team stop {team}`, add it again, and export it then")))?;
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    let (mut items, mut item_files) = (Vec::new(), BTreeMap::new());
    for (id, file) in mark.post.event.refs.iter().filter(|id| !mark.roles.contains(*id)).zip(was["items"].as_array().into_iter().flatten().filter_map(Value::as_str)) {
        let Item::Event(found) = me.fetch(id)? else { continue };
        let tags: Vec<&String> = found.event.tags.iter().filter(|t| !["starter-item:", "starter-hash:"].iter().any(|own| t.starts_with(own))).collect();
        items.push(entry(json!({ "space": places.get(&found.event.space), "file": file, "tags": tags })));
        files.insert(file.to_string(), body_of(&me, &found)?);
        item_files.insert(id.clone(), file.to_string());
    }
    let unfill = |text: &str| {
        let text = own.iter().fold(text.to_string(), |t, (id, name)| t.replace(id.as_str(), &format!("{{space_id:{name}}}")));
        fill.unapply(&item_files.iter().fold(text, |t, (id, file)| t.replace(id.as_str(), &format!("{{item_id:{file}}}"))))
    };
    let (mut agents, fallbacks) = (Vec::new(), fallbacks(&me)?);
    for (name, a) in log.roles(team) {
        let role = role_of(name);
        let mine = || grants.iter().filter(|g| g.0 == a.key);
        let places_of = |what: What| {
            let mut once = HashSet::new();
            mine().filter(|g| g.1 == what).filter_map(|g| places.get(g.2.as_ref()?)).filter(|place| once.insert(*place)).collect::<Vec<_>>()
        };
        let lead = mine().any(|g| g.1 == What::Spawn);
        let pass = !lead && mine().any(|g| g.3);
        // what it was asked to run on, and not what it fell back to
        let (mut body, mut model) = (Some(a.body.clone()), a.model.clone());
        if let Some(asked) = asked_of(&fallbacks, &a.key) {
            let (b, m) = asked.split_once(':').map_or((asked, None), |(b, m)| (b, Some(m)));
            (body, model) = (Some(b.to_string()), m.map(String::from));
        }
        if a.script.is_some() || was["any"].as_array().is_some_and(|any| any.contains(&json!(name))) {
            body = None;
        }
        let script = a.script.as_ref().map(|id| json!({ "item_file": item_files.get(id), "interpreter": a.body }));
        let seed = starter::stored_agent_seed(&me, &a.id).ok_or_else(|| bad(format!("the record of {name} cannot be read")))?;
        let (mut file, mut value) = (Value::Null, Value::Null);
        match unsaid(&seed)?.map(unfill) {
            RawSeed::Json(v) => value = v,
            RawSeed::Text(page) => {
                let free = [format!("{role}.md"), format!("{role}.page.md")].into_iter().find(|f| !files.contains_key(f)).ok_or_else(|| bad(format!("two items are called as the page of {role} would be")))?;
                file = json!(free);
                files.insert(free, page);
            }
        }
        let waits = Filter { spaces: vec![KERNEL_SPACE.into()], by: vec![a.key.clone()], tags: vec![kernel::agent::WAITS_FIRST.into()], ..Filter::default() };
        let mut wakes_on = Value::Null;
        if let Some(f) = me.query(&waits, &Cursor::default(), 1)?.0.first() {
            if let Op::Subscribe { filter: Some(on), .. } = serde_json::from_str(&body_of(&me, f)?)? {
                wakes_on = json!({ "space": on.spaces.first().and_then(|id| places.get(id)), "tags": on.tags });
            }
        }
        let label = a.label.as_ref().and_then(|l| l.strip_prefix(&format!("{team}-"))).filter(|l| *l != role);
        agents.push(entry(json!({
            "name": role, "label": label, "lead": lead, "body": body, "model": model, "effort": a.effort, "writes": a.writes, "script": script,
            "seed": file, "seed_json": value, "wakes_on": wakes_on, "read": places_of(What::Read), "write": places_of(What::Write), "pass": pass,
        })));
    }
    was["watches"].as_array_mut().into_iter().flatten().for_each(|w| w["space"] = json!(role_of(w["space"].as_str().unwrap_or_default())));
    let mine = |space: &String, key: &String| own.iter().any(|(id, _)| id == space) && !mark.watches.contains(key);
    left.extend(kernel::watch::watches(&k.store.state)?.iter().filter(|w| mine(&w.space, &w.key)).map(|w| format!("a person's watch was left out ({})", w.folder.display())));
    left.extend(kernel::watch::cmd_watches(&k.store.state)?.iter().filter(|w| mine(&w.space, &w.key)).map(|w| format!("a person's watch was left out (`{}`)", w.command.join(" "))));
    let config = entry(json!({ "description": what, "spaces": spaces, "items": items, "watches": was["watches"], "agents": agents }));
    files.insert("starter.json".into(), serde_json::to_string_pretty(&config)? + "\n");
    for (file, text) in &files {
        let path = folder.join(file);
        std::fs::create_dir_all(path.parent().unwrap_or(folder))?;
        std::fs::write(path, text)?;
    }
    println!("the team {team} is in {}: {}. `{NAME} team add` with the path of that folder adds it, here or in another project", folder.display(), files.into_keys().collect::<Vec<_>>().join(", "));
    if !left.is_empty() {
        println!("added here since, and not the team's own: {}", prompt::for_terminal(&left.join(", ")));
    }
    Ok(())
}

/// An entry of a config without the fields that say nothing: none, an empty list or text, `false`.
/// A seed is kept whatever it holds, and so is a `writes` that is false.
fn entry(mut fields: Value) -> Value {
    let nothing = [Value::Null, json!([]), json!(""), json!(false)];
    let says = |name: &str, v: &Value| if ["writes", "seed_json"].contains(&name) { !v.is_null() } else { !nothing.contains(v) };
    fields.as_object_mut().into_iter().for_each(|all| all.retain(|name, v| says(name, v)));
    fields
}

/// The text of an event, wherever it is kept.
fn body_of(me: &Session<'_>, found: &Found) -> Result<String> {
    match &found.event.body {
        Body::Text(text) => Ok(text.clone()),
        Body::Blob(b) => match me.fetch(&b.blob)? {
            Item::Blob(bytes) => String::from_utf8(bytes).map_err(|_| bad("an item of the team is not text")),
            Item::Event(_) => Err(bad("an item of the team cannot be read")),
        },
    }
}

/// A seed as its folder had it: without what an addition said to the lead (`say`).
fn unsaid(seed: &str) -> Result<RawSeed> {
    if let Ok(mut all) = serde_json::from_str::<Value>(seed) {
        // one that was made from JSON, and not a page that happens to hold some
        if !all.is_string() && serde_json::to_string(&all)? == seed {
            if let Value::Object(all) = &mut all {
                all.retain(|_, v| !v.as_str().is_some_and(|v| v.starts_with(ASKED) || v == AGAIN));
            }
            return Ok(RawSeed::Json(all));
        }
    }
    let mut page = seed.to_string();
    for said in [ASKED, AGAIN] {
        if let Some((before, _)) = page.trim_end().rsplit_once("\n\n").filter(|(_, last)| last.starts_with(said)) {
            page = format!("{before}\n");
        }
    }
    Ok(RawSeed::Text(page))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The binary carries every file of `teams/`, and the list names every folder of it.
    #[test]
    fn the_index_is_the_folder() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teams");
        let folders: Vec<PathBuf> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().path()).filter(|p| p.join("starter.json").is_file()).collect();
        let listed: BTreeMap<String, String> = serde_json::from_str(INDEX).unwrap();
        assert_eq!(listed.into_keys().collect::<HashSet<_>>(), folders.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect());
        let mut count = 0;
        for file in folders.iter().flat_map(|p| std::fs::read_dir(p).unwrap()).map(|e| e.unwrap().path()) {
            let rel = file.strip_prefix(&root).unwrap().display().to_string();
            assert!(FILES.iter().any(|(team, name, text)| rel == format!("{team}/{name}") && *text == std::fs::read_to_string(&file).unwrap()), "{rel} is not in the binary");
            count += 1;
        }
        assert_eq!(count, FILES.len());
        // one scoreboard, in two places
        assert_eq!(include_str!("../../teams/hillclimb/scoreboard.py"), crate::SCOREBOARD);
    }
}
