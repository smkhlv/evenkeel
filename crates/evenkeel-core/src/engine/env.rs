//! The environment of a run's command (PROTOCOL.md section 17).

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use evenkeel_sys::spawn::{HOLD_FD, HOLD_FD_VAR};

use crate::spec::HoldName;

/// The hold whose descriptor the command inherits, at 3 or where [`HOLD_FD_VAR`] says.
pub const HOLD: &str = "EVENKEEL_HOLD";
/// Why the command runs outside the budget.
pub const UNBUDGETED: &str = "EVENKEEL_UNBUDGETED";
/// Telemetry is on for the run the command runs under.
pub const TELEMETRY: &str = "EVENKEEL_TELEMETRY";
/// The prefix of every grant variable an older client set.
const GRANTED: &str = "EVENKEEL_GRANTED_";

/// Whether `key` is grant context, which a command gets only from its own run; the state
/// directory's override is not.
fn is_context(key: &OsStr) -> bool {
    key.as_bytes().starts_with(GRANTED.as_bytes())
        || [HOLD, HOLD_FD_VAR, UNBUDGETED, TELEMETRY]
            .iter()
            .any(|k| key == *k)
}

/// The command's environment: `inherited` without its grant context, each duplicated key at its
/// last value, then in section 17's order `EVENKEEL_HOLD` naming `hold` and `EVENKEEL_HOLD_FD` the
/// number of its descriptor when that is not 3, `EVENKEEL_UNBUDGETED` with the reason `unbudgeted`
/// when it is not empty, and `EVENKEEL_TELEMETRY=1` when the run records telemetry. Bytes pass
/// through as they came, valid UTF-8 or not.
pub fn child_env(
    hold: Option<(&HoldName, i32)>,
    unbudgeted: Option<&[u8]>,
    telemetry: bool,
    inherited: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let later = |i: usize, key: &OsStr| inherited.iter().skip(i + 1).any(|(k, _)| k == key);
    let mut env: Vec<(OsString, OsString)> = (inherited.iter().enumerate())
        .filter(|&(i, (k, _))| !is_context(k) && !later(i, k))
        .map(|(_, kv)| kv.clone())
        .collect();
    if let Some((name, at)) = hold.and_then(|(name, at)| Some((name.format()?, at))) {
        env.push((HOLD.into(), name.into()));
        if at != HOLD_FD {
            env.push((HOLD_FD_VAR.into(), at.to_string().into()));
        }
    }
    if let Some(reason) = unbudgeted.filter(|r| !r.is_empty()) {
        env.push((UNBUDGETED.into(), OsString::from_vec(reason.to_vec())));
    }
    if telemetry {
        env.push((TELEMETRY.into(), "1".into()));
    }
    env
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Each case of the command's environment, byte for byte: the inherited context goes, a
    /// duplicated key keeps its last value, a value that is not UTF-8 passes intact, and the run's own
    /// variables follow in section 17's order. Mutation: keep an inherited `EVENKEEL_HOLD`, and
    /// every row reddens.
    #[test]
    fn the_environment_order_table() {
        const NAME: &str = "01791720600000000000-0000004711-000001-gate";
        let hold = HoldName::parse(NAME.as_bytes()).unwrap();
        let inherited: Vec<(OsString, OsString)> = [
            ("PATH", &b"/bin"[..]),
            ("A", b"1"),
            ("EVENKEEL_HOLD", b"01791720000000000000-0000000007-000001"),
            ("EVENKEEL_HOLD_FD", b"12"),
            ("EVENKEEL_GRANTED_MEM", b"4096"),
            ("EVENKEEL_GRANTED_CPU", b"2"),
            ("EVENKEEL_UNBUDGETED", b"the parent's"),
            ("EVENKEEL_TELEMETRY", b"1"),
            ("EVENKEEL_STATE_DIR", b"/s"),
            ("A", b"2"),
            ("BIN", b"\xff\xfe"),
        ]
        .iter()
        .map(|(k, v)| ((*k).into(), OsString::from_vec(v.to_vec())))
        .collect();
        let show = |env: Vec<(OsString, OsString)>| {
            let kv = env.iter().map(|(k, v)| {
                let (k, v) = (k.as_bytes().escape_ascii(), v.as_bytes().escape_ascii());
                format!("{k}={v}")
            });
            kv.collect::<Vec<_>>().join(" ")
        };
        let base = r"PATH=/bin EVENKEEL_STATE_DIR=/s A=2 BIN=\xff\xfe";
        let rows = [
            ("admitted", Some(3), None, false, " EVENKEEL_HOLD=$H"),
            (
                "admitted, with 3 in use",
                Some(10),
                None,
                false,
                " EVENKEEL_HOLD=$H EVENKEEL_HOLD_FD=10",
            ),
            (
                "fail-open with its hold, recording",
                Some(3),
                Some("state dir gone"),
                true,
                " EVENKEEL_HOLD=$H EVENKEEL_UNBUDGETED=state dir gone EVENKEEL_TELEMETRY=1",
            ),
            (
                "fail-open without a hold",
                None,
                Some("timeout"),
                false,
                " EVENKEEL_UNBUDGETED=timeout",
            ),
            (
                "an empty reason is none",
                None,
                Some(""),
                true,
                " EVENKEEL_TELEMETRY=1",
            ),
            ("nothing of its own", None, None, false, ""),
        ];
        for (name, held, reason, telemetry, own) in rows {
            let env = child_env(
                held.map(|at| (&hold, at)),
                reason.map(str::as_bytes),
                telemetry,
                &inherited,
            );
            let want = format!("{base}{}", own.replace("$H", NAME));
            assert_eq!(show(env), want, "{name}");
        }
    }
}
