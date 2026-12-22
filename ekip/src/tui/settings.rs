//! Local cockpit controls. Only explicit edits make it into the swarm's log.
use super::{App, FeedItem, FeedKind};
use crate::config_outbox::{KIND, SPACE};
use kernel::holds::State;
use kernel::{body, prompt, Error, Kernel, Result};

const USAGE: &str = "/budget 15M  ·  /model <name> <model>  ·  /effort <name> low|medium|high|max";
const RECOVERY: &str = "/recovery <space> [pause | resume | prefer <bodies…> | attempts <n> | cooldown <ms> | width <n> | clear]";

fn notice(app: &mut App, text: &str) {
    app.push_main(FeedItem {
        kind: FeedKind::System,
        author: kernel::NAME.into(),
        meta: String::new(),
        body: prompt::for_terminal(text).replace(['\r', '\n'], " "),
        quoted: None,
        orchestrator: false,
        at: Some(kernel::kernel::wall_clock()),
        recipients: Vec::new(),
        mentions: Vec::new(),
        mention_event: None,
    });
}

fn budget(k: &Kernel) -> Result<String> {
    let limit = k.budget()?.map_or_else(|| "unset".to_string(), |n| n.to_string());
    let (_, live, u) = super::session_usage(k, kernel::kernel::wall_clock())?;
    let open = live.iter().filter_map(|s| s.budget_estimate).fold(0, u64::saturating_add);
    let cost = if u.cost_reports == 0 {
        "no cost reports".to_string()
    } else {
        format!("cost reported for {}/{} sessions · {:.6} in harness currency units", u.cost_reports, u.sessions, u.reported_cost_millionths as f64 / 1_000_000.0)
    };
    let live = if open > 0 { format!(" · ~{open} open estimate") } else { String::new() };
    Ok(format!(
        "Daily {} budget · {} / {limit} charged at close{live} · {} reported ({} fresh input, {} cache writes, {} cache reads, {} output, {} unsplit) · {} context estimate · {} allowance for {} unreported · {cost}",
        k.budget_basis.label(), u.charged(k.budget_basis), u.reported_total, u.fresh_input, u.cache_write, u.cache_read, u.output, u.unsplit_total, u.estimated_context, u.allowance, u.unreported_sessions
    ))
}

fn edit(k: &Kernel, person: Option<&str>, app: &mut App, words: &[&str]) -> Result<()> {
    match words {
        ["/recovery"] => {
            notice(app, RECOVERY);
            notice(app, "In #main try “Pause recovery” or “For recovery in #work, prefer codex over claude and wait 30 seconds between attempts”.");
            return Ok(());
        }
        ["/budget"] => {
            notice(app, &budget(k)?);
            return Ok(());
        }
        ["/config"] | ["/model"] | ["/effort"] => {
            notice(app, &budget(k)?);
            for (name, spec) in body::bodies(&k.store)? {
                if !spec.acp.is_empty() {
                    notice(app, &format!("{name} · model {} · effort {}", spec.model.as_deref().unwrap_or("default"), spec.effort.as_deref().unwrap_or("default")));
                }
            }
            notice(app, USAGE);
            notice(app, RECOVERY);
            notice(app, "Budget changes apply now. Model and effort defaults apply to future sessions without overrides.");
            return Ok(());
        }
        _ => {}
    }
    let me = k.session_as(person.ok_or_else(|| Error::Bad("Read-only terminal".into()))?)?;
    if !me.is_person()? {
        return Err(Error::Bad("Only a person can change settings here".into()));
    }
    match words {
        ["/recovery", name, args @ ..] => {
            let space = k.space_named(&me.id(), name)?;
            let human = if args.is_empty() {
                me.recovery_strategy(&space, &me.id())?.human
            } else {
                let invalid = || Error::Bad(RECOVERY.into());
                me.edit_recovery_overrides(&space, |settings| {
                    match args {
                        ["pause"] => settings.paused = Some(true),
                        ["resume"] => settings.paused = None,
                        ["prefer", names @ ..] if !names.is_empty() => settings.prefer = Some(names.iter().map(|s| s.to_string()).collect()),
                        ["attempts", n] => settings.max_attempts = Some(n.parse().map_err(|_| invalid())?),
                        ["cooldown", n] => settings.cooldown_ms = Some(n.parse().map_err(|_| invalid())?),
                        ["width", n] => settings.target_parallelism = Some(n.parse().map_err(|_| invalid())?),
                        ["clear"] => *settings = Default::default(),
                        _ => return Err(invalid()),
                    }
                    Ok(())
                })?
            };
            let json = serde_json::to_string(&human)?;
            let summary = if json == "{}" { "none, coordinator defaults apply" } else { &json };
            notice(app, &format!("Recovery overrides for {name} · {summary}"));
        }
        ["/budget", amount] => {
            let n = crate::tokens(amount)?;
            if n == 0 {
                return Err(Error::Bad("Use a positive daily budget, e.g. /budget 15M".into()));
            }
            me.set_budget(n)?;
            notice(app, &format!("Daily {} budget set to {n} tokens. Effective now.", k.budget_basis.label()));
        }
        [cmd @ ("/model" | "/effort"), name, value] => {
            let field = &cmd[1..];
            if field == "model" && !kernel::agent::model_ok(value) {
                return Err(Error::Bad("Invalid model name".into()));
            }
            if field == "effort" && !kernel::agent::effort_ok(value) {
                return Err(Error::Bad("Effort must be low, medium, high or max".into()));
            }
            if body::bodies(&k.store)?.get(*name).is_none_or(|s| s.acp.is_empty()) {
                return Err(Error::Bad("Unknown name. Type /config to see available models.".into()));
            }
            // A similarly named chat space must never receive an operation.
            let space = k.space_id(SPACE)?;
            let key = k.store.load_key(&format!("adapter-{SPACE}"))?.id();
            if !k.outboxes()?.iter().any(|o| o.space == space && o.key == key && o.kinds.iter().any(|kind| kind.name == KIND)) {
                return Err(Error::Bad("The live configuration adapter is unavailable".into()));
            }
            let op = serde_json::json!({"op": "set_body", "body": name, (field): value});
            let act = me.emit(&space, op.to_string().as_str(), &[], &[format!("do:{KIND}")], None, None)?;
            let change = format!("{name} {field} → {value}");
            notice(app, &format!("Requested {change}"));
            app.pending_settings.insert(act.id, change);
        }
        _ => return Err(Error::Bad(USAGE.into())),
    }
    Ok(())
}

/// Consume these commands even on error so they never become a chat instruction.
pub(super) fn handle(k: &Kernel, person: Option<&str>, app: &mut App, line: &str) -> bool {
    if app.active_space == prompt::FIRST_SPACE && !line.starts_with('/') {
        if let Some(result) = person.and_then(|who| crate::steering::from_main(k, who, line)) {
            notice(app, &result.unwrap_or_else(|e| format!("Recovery settings unchanged · {e}")));
            return true;
        }
    }
    let mut parts = line.split_whitespace();
    if !matches!(parts.next(), Some("/config" | "/budget" | "/model" | "/effort" | "/recovery")) {
        return false;
    }
    if app.active_space != prompt::FIRST_SPACE {
        app.flash("Settings are available in #main. Press Esc to return.");
    } else if line.contains(['\r', '\n']) {
        notice(app, "Enter one settings command per line.");
    } else if let Err(e) = edit(k, person, app, &line.split_whitespace().collect::<Vec<_>>()) {
        notice(app, &format!("Settings · {e}"));
    }
    true
}

/// A request is only a request until the adapter acknowledges it.
pub(super) fn check(app: &mut App, cards: &[kernel::outbox::Card]) {
    if app.pending_settings.is_empty() {
        return;
    }
    for card in cards {
        let state = match card.state {
            State::Waiting | State::Going => continue,
            State::Done => "Saved for future sessions",
            State::Failed => "Could not save",
            _ => "Cancelled",
        };
        if let Some(change) = app.pending_settings.remove(&card.act) {
            notice(app, &format!("{state} · {change}"));
            app.mark_main_unread();
        }
    }
}
