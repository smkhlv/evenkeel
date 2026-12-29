//! The rule of the queue (PROTOCOL.md section 12.6): what lets a run start beside others. Slots
//! count the heavy runs, whatever the memory; the memory rule counts none and starts a run when its
//! need fits the room.

use crate::hooks;

/// The most slots a configuration may ask for.
pub const MAX_SLOTS: i64 = 64;

/// What lets a run start beside others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// As many runs as the memory they need leaves room for.
    Memory,
    /// So many heavy runs at once.
    Slots(Slots),
}

/// The slots rule. Light runs take no slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slots {
    /// How many heavy runs go on at once, at least 1.
    pub heavy: u32,
    /// A heavy run does not start beside another while its need is over the room and the machine
    /// stalls on memory.
    pub guard: bool,
    /// A run is light also when it is long but uses little of the machine.
    pub small: bool,
}

impl Default for Slots {
    fn default() -> Slots {
        Slots {
            heavy: 2,
            guard: false,
            small: false,
        }
    }
}

impl Default for Rule {
    /// Two slots, and in a test build the rule the environment names.
    fn default() -> Rule {
        match hooks::memory_rule() {
            true => Rule::Memory,
            false => Rule::Slots(Slots::default()),
        }
    }
}

impl Rule {
    /// The name the configuration gives the rule.
    pub fn name(self) -> &'static str {
        match self {
            Rule::Memory => "memory",
            Rule::Slots(_) => "slots",
        }
    }

    /// The rule the table `[queue]` asks for: `rule`, `slots`, `guard` and `small`, each with its
    /// default when absent. A known key with a bad value is an error, as is one of the slots rule
    /// under the memory rule, where it would change nothing.
    pub(crate) fn parse(queue: &toml::Table) -> Result<Rule, String> {
        let bad =
            |key: &str, v: &toml::Value, want: &str| format!("[queue] {key} {v}: want {want}");
        let default = match queue.get("rule") {
            None if ["slots", "guard", "small"]
                .iter()
                .any(|k| queue.contains_key(*k)) =>
            {
                Rule::Slots(Slots::default())
            }
            None => Rule::default(),
            Some(v) => match v.as_str() {
                Some("slots") => Rule::Slots(Slots::default()),
                Some("memory") => Rule::Memory,
                _ => return Err(bad("rule", v, "\"slots\" or \"memory\"")),
            },
        };
        let Rule::Slots(mut slots) = default else {
            let set = ["slots", "guard", "small"].into_iter();
            return match set.into_iter().find(|k| queue.contains_key(*k)) {
                Some(key) => Err(format!("[queue] {key}: the memory rule has no slots")),
                None => Ok(Rule::Memory),
            };
        };
        if let Some(v) = queue.get("slots") {
            let n = v.as_integer().filter(|n| (1..=MAX_SLOTS).contains(n));
            let n = n.and_then(|n| u32::try_from(n).ok());
            slots.heavy = n.ok_or_else(|| bad("slots", v, "a whole number from 1 to 64"))?;
        }
        for (key, to) in [("guard", &mut slots.guard), ("small", &mut slots.small)] {
            if let Some(v) = queue.get(key) {
                *to = v.as_bool().ok_or_else(|| bad(key, v, "true or false"))?;
            }
        }
        Ok(Rule::Slots(slots))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Two slots with neither option are the default, each key replaces its own part, and a value
    /// that means nothing is refused with the key and what it wants, never read as the default.
    /// Mutations: read a bad `slots` as 2; let `slots = 0` through, which would start nothing;
    /// ignore `slots` under the memory rule.
    #[test]
    fn the_queue_table_reads_key_by_key() {
        let slots = |heavy, guard, small| {
            Ok(Rule::Slots(Slots {
                heavy,
                guard,
                small,
            }))
        };
        let err = |text: &str| Err(text.to_owned());
        for (text, want) in [
            ("", slots(2, false, false)),
            ("rule = \"slots\"", slots(2, false, false)),
            ("slots = 3", slots(3, false, false)),
            ("slots = 1\nguard = true", slots(1, true, false)),
            ("rule = \"slots\"\nsmall = true", slots(2, false, true)),
            ("rule = \"memory\"", Ok(Rule::Memory)),
            ("other = 1", slots(2, false, false)),
            (
                "slots = 0",
                err("[queue] slots 0: want a whole number from 1 to 64"),
            ),
            (
                "slots = 65",
                err("[queue] slots 65: want a whole number from 1 to 64"),
            ),
            (
                "slots = \"2\"",
                err("[queue] slots \"2\": want a whole number from 1 to 64"),
            ),
            ("guard = 1", err("[queue] guard 1: want true or false")),
            (
                "rule = \"fast\"",
                err("[queue] rule \"fast\": want \"slots\" or \"memory\""),
            ),
            (
                "rule = \"memory\"\nslots = 2",
                err("[queue] slots: the memory rule has no slots"),
            ),
        ] {
            assert_eq!(Rule::parse(&text.parse().unwrap()), want, "{text}");
        }
    }
}
