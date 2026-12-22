//! A coordinator's defaults and the person's overrides are independent signed
//! events in a plain space. Only the envelope participates in decisions.
use crate::{bad, Event, Item, Result, Session};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MARK: &str = "ekip-recovery-v1";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Strategy {
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub prefer: Option<Vec<String>>,
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub cooldown_ms: Option<u64>,
    #[serde(default, deserialize_with = "crate::event::present", skip_serializing_if = "Option::is_none")]
    pub target_parallelism: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct StrategyView {
    pub revision: String,
    pub swarm: Strategy,
    pub human: Strategy,
    pub effective: Strategy,
}

impl Strategy {
    fn tags(&self) -> Result<Vec<String>> {
        if self.max_attempts == Some(0)
            || self.target_parallelism == Some(0)
            || self.cooldown_ms.is_some_and(|n| n > crate::event::MAX_SAFE)
        {
            return bad("recovery needs positive attempts and parallelism and a safe cooldown in milliseconds");
        }
        if let Some(names) = &self.prefer {
            for (i, name) in names.iter().enumerate() {
                if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) || names[..i].contains(name) {
                    return bad("prefer needs distinct body names");
                }
            }
        }
        let mut tags = vec![MARK.to_owned()];
        if let Value::Object(fields) = serde_json::to_value(self)? {
            for (name, value) in fields {
                let tag = format!("recovery:{name}={value}");
                if !crate::event::label_ok(&tag, crate::event::TAG_MAX) {
                    return bad("recovery preference too long for a tag");
                }
                tags.push(tag);
            }
        }
        Ok(tags)
    }

    fn from_tags(tags: &[String]) -> Result<Self> {
        let mut fields = serde_json::Map::new();
        for tag in tags.iter().filter(|s| *s != MARK) {
            let Some((name, value)) = tag.strip_prefix("recovery:").and_then(|s| s.split_once('=')) else {
                return bad("malformed recovery settings");
            };
            if fields.insert(name.to_string(), serde_json::from_str(value)?).is_some() {
                return bad("duplicate recovery setting");
            }
        }
        let strategy: Self = serde_json::from_value(Value::Object(fields))?;
        strategy.tags()?;
        Ok(strategy)
    }
}

impl Session<'_> {
    pub(crate) fn plain_coordination_space(&self, space: &str) -> Result<()> {
        if space == crate::KERNEL_SPACE
            || !self.k.can_read(&self.id(), space)?
            || self.k.outbox_kinds_of(space)?.is_some()
            || self
                .k
                .conn
                .query_row("SELECT EXISTS(SELECT 1 FROM gates WHERE space=?1)", [space], |row| {
                    row.get::<_, bool>(0)
                })?
        {
            return bad("coordination requires a readable plain space");
        }
        Ok(())
    }

    // The local stamp decides who can steer. An agent cannot choose a layer
    // in the payload. Undo reveals the preceding setting in that layer.
    fn strategy_head(&self, space: &str, coordinator: Option<&str>) -> Result<Option<Event>> {
        let id: Option<String> = self
            .k
            .conn
            .prepare_cached(
                "SELECT e.id FROM events e JOIN tags t ON e.seq=t.seq
             WHERE e.space=?1 AND t.tag=?2 AND e.stamped
             AND ((?3 IS NULL AND e.origin='person') OR (e.by=?3 AND e.origin='internal'))
             AND NOT EXISTS (SELECT 1 FROM undone u WHERE u.undid=e.id)
             ORDER BY e.seq DESC LIMIT 1",
            )?
            .query_row(params![space, MARK, coordinator], |row| row.get(0))
            .optional()?;
        let Some(id) = id else { return Ok(None) };
        // Use the ordinary read path, including the session's taint accounting.
        let Item::Event(found) = self.fetch(&id)? else {
            return bad("missing recovery event");
        };
        Ok(Some(found.event))
    }

    pub fn recovery_strategy(&self, space: &str, coordinator: &str) -> Result<StrategyView> {
        self.k.tx(|| {
            self.plain_coordination_space(space)?;
            let own = self.strategy_head(space, Some(coordinator))?;
            let steer = self.strategy_head(space, None)?;
            let layer = |head: &Option<Event>| {
                head.as_ref()
                    .map(|e| Strategy::from_tags(&e.tags))
                    .transpose()
                    .map(Option::unwrap_or_default)
            };
            let swarm = layer(&own)?;
            let human = layer(&steer)?;
            let effective = Strategy {
                paused: human.paused.or(swarm.paused),
                prefer: human.prefer.clone().or_else(|| swarm.prefer.clone()),
                max_attempts: human.max_attempts.or(swarm.max_attempts),
                cooldown_ms: human.cooldown_ms.or(swarm.cooldown_ms),
                target_parallelism: human.target_parallelism.or(swarm.target_parallelism),
            };
            let revision = format!(
                "{}:{}",
                own.map(|e| e.id).unwrap_or_default(),
                steer.map(|e| e.id).unwrap_or_default()
            );
            Ok(StrategyView {
                revision,
                swarm,
                human,
                effective,
            })
        })
    }

    pub fn set_recovery(&self, space: &str, strategy: &Strategy) -> Result<Event> {
        self.set_recovery_at(space, strategy, None)
    }

    /// Reject a coordinator's read-modify-write if a new steer intervened.
    pub(crate) fn set_recovery_at(&self, space: &str, strategy: &Strategy, revision: Option<&str>) -> Result<Event> {
        self.k.tx(|| {
            self.plain_coordination_space(space)?;
            let tags = strategy.tags()?;
            let me = self.id();
            if let Some(expected) = revision {
                if self.recovery_strategy(space, &me)?.revision != expected {
                    return bad("recovery strategy changed; query again");
                }
            }
            let layer = (!self.is_person()?).then_some(me.as_str());
            if let Some(head) = self.strategy_head(space, layer)? {
                if head.tags == tags && self.k.grant_for(&me, crate::What::Write, Some(space), false)?.is_some() {
                    return Ok(head);
                }
            }
            self.emit(space, serde_json::to_string(strategy)?, &[], &tags, None, None)
        })
    }

    /// Edit one override without replacing unrelated changes made in another
    /// terminal. The closure runs inside the same transaction as the write.
    pub fn edit_recovery_overrides(&self, space: &str, edit: impl FnOnce(&mut Strategy) -> Result<()>) -> Result<Strategy> {
        self.k.tx(|| {
            if !self.is_person()? {
                return bad("only a person can edit recovery overrides");
            }
            let mut human = self.recovery_strategy(space, &self.id())?.human;
            edit(&mut human)?;
            self.set_recovery(space, &human)?;
            Ok(human)
        })
    }
}
