//! A small offline path for explicit recovery instructions at the person's
//! terminal. Never called on agent messages, event bodies or repository text.
use kernel::{body, strategy::Strategy, Error, Kernel, Result, Session};

#[derive(Debug, PartialEq)]
enum Edit {
    Show,
    Clear,
    Pause,
    Resume,
    Change(Strategy),
}

fn number(s: &str) -> Option<u32> {
    if let Some(n) = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ]
    .iter()
    .position(|v| *v == s)
    {
        return Some(n as u32);
    }
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn duration(n: &str, unit: &str) -> Option<u64> {
    let scale = match unit {
        "ms" | "millisecond" | "milliseconds" => 1,
        "second" | "seconds" => 1_000,
        "minute" | "minutes" => 60_000,
        "hour" | "hours" => 3_600_000,
        _ => return None,
    };
    Some(u64::from(number(n)?) * scale)
}

// Consume the entire sentence before making a single edit. A qualifier like
// "until Friday" or "for review only" must never become a permanent override.
fn parse(line: &str, scoped: bool) -> Option<(&str, Edit)> {
    if line.len() > 512 || line.contains(['\n', '\r', '?', '"', '\'', '`']) {
        return None;
    }
    let line = line.strip_suffix(['.', '!']).unwrap_or(line);
    let words: Vec<_> = line.split_whitespace().collect();
    let words = words.strip_prefix(&["please"]).unwrap_or(&words);
    let mut space = crate::WORK_SPACE;
    let clauses = match words {
        ["pause", "recovery"] => return Some((space, Edit::Pause)),
        ["resume", "recovery"] => return Some((space, Edit::Resume)),
        ["show", "recovery", "settings"] => return Some((space, Edit::Show)),
        ["clear", "recovery", "overrides"] => return Some((space, Edit::Clear)),
        ["pause", "recovery", "in", name] => return Some((scope(name)?, Edit::Pause)),
        ["resume", "recovery", "in", name] => return Some((scope(name)?, Edit::Resume)),
        ["show", "recovery", "settings", "in", name] => return Some((scope(name)?, Edit::Show)),
        ["clear", "recovery", "overrides", "in", name] => return Some((scope(name)?, Edit::Clear)),
        ["for", "recovery", "in", name, rest @ ..] => {
            space = scope(name.strip_suffix(',').unwrap_or(name))?;
            rest
        }
        ["for", "recovery" | "recovery,", rest @ ..] => rest,
        [rest @ .., "for", "recovery"] => rest,
        _ if scoped => words,
        _ => return None,
    };
    let mut patch = Strategy::default();
    for clause in clauses.split(|s| *s == "and") {
        match clause {
            ["prefer", first] if patch.prefer.is_none() => patch.prefer = Some(vec![first.to_string()]),
            ["prefer", first, "over" | "then", second] if patch.prefer.is_none() => {
                patch.prefer = Some(vec![first.to_string(), second.to_string()])
            }
            ["use", n, "worker" | "workers"] | ["target", n, "worker" | "workers"] if patch.target_parallelism.is_none() => {
                patch.target_parallelism = Some(number(n)?)
            }
            ["allow", n, "attempt" | "attempts"]
            | ["allow", "up", "to", n, "attempt" | "attempts"]
            | ["use", "at", "most", n, "attempt" | "attempts"]
                if patch.max_attempts.is_none() =>
            {
                patch.max_attempts = Some(number(n)?)
            }
            ["wait", n, unit, "between", "attempts"] | ["wait", n, unit, "before", "retrying"] if patch.cooldown_ms.is_none() => {
                patch.cooldown_ms = Some(duration(n, unit)?)
            }
            _ => return None,
        }
    }
    Some((space, Edit::Change(patch)))
}

fn scope(word: &str) -> Option<&str> {
    let name = word.strip_prefix('#')?;
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')).then_some(name)
}

fn apply(k: &Kernel, me: &Session<'_>, name: &str, edit: Edit) -> Result<String> {
    let space = k.space_named(&me.id(), name)?;
    let settings = if edit == Edit::Show {
        me.recovery_strategy(&space, &me.id())?.human
    } else {
        me.edit_recovery_overrides(&space, |state| {
            match edit {
                Edit::Pause => state.paused = Some(true),
                Edit::Resume => state.paused = None,
                Edit::Clear => *state = Strategy::default(),
                Edit::Change(patch) => {
                    if let Some(mut names) = patch.prefer {
                        let available = body::bodies(&k.store)?;
                        for item in &mut names {
                            let mut found = available.keys().filter(|n| n.eq_ignore_ascii_case(item));
                            let Some(key) = found.next().filter(|_| found.next().is_none()) else {
                                return Err(Error::Bad("Use a configured body name from /config.".into()));
                            };
                            *item = key.clone();
                        }
                        state.prefer = Some(names);
                    }
                    state.cooldown_ms = patch.cooldown_ms.or(state.cooldown_ms);
                    state.max_attempts = patch.max_attempts.or(state.max_attempts);
                    state.target_parallelism = patch.target_parallelism.or(state.target_parallelism);
                }
                Edit::Show => unreachable!(),
            }
            Ok(())
        })?
    };
    let mut summary = Vec::new();
    if let Some(paused) = settings.paused {
        summary.push(if paused { "new assignments paused" } else { "pause disabled" }.to_owned());
    }
    if let Some(order) = settings.prefer {
        summary.push(format!("prefer {}", order.join(" then ")));
    }
    if let Some(n) = settings.max_attempts {
        summary.push(format!("attempt limit {n} including initial"));
    }
    if let Some(n) = settings.cooldown_ms {
        summary.push(format!("minimum wait {n} ms"));
    }
    if let Some(n) = settings.target_parallelism {
        summary.push(format!("worker target {n}"));
    }
    if summary.is_empty() {
        summary.push("none, coordinator defaults apply".into());
    }
    Ok(format!("Recovery overrides for #{name} · {}", summary.join(" · ")))
}

pub fn from_main(k: &Kernel, person: &str, line: &str) -> Option<Result<String>> {
    let text = line.to_ascii_lowercase();
    let (space, edit) = parse(&text, false)?;
    // Command words are case insensitive. Space names are not.
    let space = line
        .split_whitespace()
        .find_map(|s| s.strip_prefix('#'))
        .map(|s| s.trim_end_matches([',', '.', '!']))
        .unwrap_or(space);
    Some(k.session_as(person).and_then(|me| apply(k, &me, space, edit)))
}

pub fn say(k: &Kernel, me: &Session<'_>, space: &str, line: &str) -> Result<String> {
    let text = line.trim().to_ascii_lowercase();
    let (_, edit) = parse(&text, true).filter(|_| !text.contains('#')).ok_or_else(|| {
        Error::Bad("Use one explicit recovery instruction for the selected space, e.g. 'prefer codex over claude'.".into())
    })?;
    apply(k, me, space, edit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_unambiguous_recovery_instruction_gets_a_local_edit() {
        for line in [
            "can you pause recovery?",
            "if needed, pause recovery",
            "do not pause recovery",
            "pause recovery until tomorrow",
            "please pause recovery and delete the test",
            "prefer codex for implementation",
            "prefer codex over claude",
            "use two workers",
            "for recovery, use two workers and use three workers",
            "for recovery, prefer codex for review only",
            "for recovery, allow 1.5 attempts",
            "for recovery, wait 2 weeks between attempts",
            "for recovery, use two workers and",
            "pause recovery\nresume recovery",
            "she said pause recovery",
            "pause recovery in another space",
            "for recovery, switch on refusal",
            "resume recovery?",
        ] {
            assert!(parse(line, false).is_none(), "{line}");
        }
        assert_eq!(
            parse("prefer codex over claude for recovery", false),
            Some((
                "work",
                Edit::Change(Strategy {
                    prefer: Some(vec!["codex".into(), "claude".into()]),
                    ..Default::default()
                })
            ))
        );
        assert_eq!(
            parse("for recovery in #ops, allow up to four attempts and target 2 workers", false),
            Some((
                "ops",
                Edit::Change(Strategy {
                    max_attempts: Some(4),
                    target_parallelism: Some(2),
                    ..Default::default()
                })
            ))
        );
    }
}
