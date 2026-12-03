//! Telegram text commands and button callbacks → actions. Pure, tested.
//! There is deliberately no withdraw/transfer command.
use mirror_common::config::NotifyLevel;
use mirror_common::events::{Command, PositionView};

#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    Status,
    Positions,
    Pnl,
    Leaders,
    Latency,
    Digest,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Cmd(Command),
    Query(Query),
    Notify(Option<NotifyLevel>),
    Help,
    Reply(String),
}

pub const HELP: &str = "/status /positions /pnl /leaders /latency /digest\n/pause /resume /pause_leader &lt;name&gt; /resume_leader &lt;name&gt;\n/set &lt;key&gt; &lt;value&gt;\n/kill (stop new buys)\n/sellall confirm (market-exit everything)\n/mode shadow | /mode live GO LIVE\n/quiet [all|trades_only|exits_and_alerts|critical_only|off]";

pub fn parse(text: &str) -> Action {
    let t = text.trim();
    let (head, rest) = t.split_once(char::is_whitespace).map(|(a, b)| (a, b.trim())).unwrap_or((t, ""));
    let cmd = head.split('@').next().unwrap_or(head).to_lowercase();
    let arg = |a: &str| a.to_string();
    match cmd.as_str() {
        "/start" | "/help" => Action::Help,
        "/status" => Action::Query(Query::Status),
        "/positions" => Action::Query(Query::Positions),
        "/pnl" => Action::Query(Query::Pnl),
        "/leaders" => Action::Query(Query::Leaders),
        "/latency" => Action::Query(Query::Latency),
        "/digest" => Action::Query(Query::Digest),
        "/pause" => Action::Cmd(Command::PauseBuys),
        "/resume" => Action::Cmd(Command::ResumeBuys),
        "/kill" => Action::Cmd(Command::Kill),
        "/pause_leader" if !rest.is_empty() => Action::Cmd(Command::PauseLeader { name: arg(rest) }),
        "/resume_leader" if !rest.is_empty() => Action::Cmd(Command::ResumeLeader { name: arg(rest) }),
        "/set" => match rest.split_once(char::is_whitespace) {
            Some((k, v)) if !v.trim().is_empty() => Action::Cmd(Command::Set { key: k.into(), value: v.trim().into() }),
            _ => Action::Reply("usage: /set section.key value".into()),
        },
        "/sellall" => {
            if rest.eq_ignore_ascii_case("confirm") {
                Action::Cmd(Command::PanicSell)
            } else {
                Action::Reply("This market-sells EVERY position. Send <code>/sellall confirm</code> to proceed.".into())
            }
        }
        "/mode" => {
            let mut it = rest.splitn(2, char::is_whitespace);
            match it.next().unwrap_or("") {
                "shadow" => Action::Cmd(Command::SetMode { mode: "shadow".into(), confirmation: None }),
                "live" => Action::Cmd(Command::SetMode { mode: "live".into(), confirmation: it.next().map(|s| s.trim().to_string()) }),
                _ => Action::Reply("usage: /mode shadow | /mode live GO LIVE".into()),
            }
        }
        "/quiet" => match rest {
            "" => Action::Notify(Some(NotifyLevel::CriticalOnly)),
            "off" => Action::Notify(None),
            "all" => Action::Notify(Some(NotifyLevel::All)),
            "trades_only" => Action::Notify(Some(NotifyLevel::TradesOnly)),
            "exits_and_alerts" => Action::Notify(Some(NotifyLevel::ExitsAndAlerts)),
            "critical_only" => Action::Notify(Some(NotifyLevel::CriticalOnly)),
            _ => Action::Reply("usage: /quiet [level|off]".into()),
        },
        _ => Action::Reply("Unknown command. /help".into()),
    }
}

/// Button callbacks: `s|<pct>|<mint>` sells pct of every lot in that mint,
/// `pl|<leader>` pauses the leader.
pub fn callback(data: &str, positions: &[PositionView]) -> Vec<Command> {
    let parts: Vec<&str> = data.split('|').collect();
    match parts.as_slice() {
        ["s", pct, mint] => {
            let Ok(p) = pct.parse::<u32>() else { return vec![] };
            if p == 0 || p > 100 {
                return vec![];
            }
            positions.iter().filter(|x| x.mint == *mint).map(|x| Command::SellLot { lot_id: x.lot_id.clone(), fraction: p as f64 / 100.0 }).collect()
        }
        ["pl", name] => vec![Command::PauseLeader { name: name.to_string() }],
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parsing() {
        assert_eq!(parse("/kill"), Action::Cmd(Command::Kill));
        assert_eq!(parse("/status@MirrorBot"), Action::Query(Query::Status));
        assert!(matches!(parse("/sellall"), Action::Reply(_)));
        assert_eq!(parse("/sellall confirm"), Action::Cmd(Command::PanicSell));
        assert_eq!(parse("/set risk.max_open_positions 5"), Action::Cmd(Command::Set { key: "risk.max_open_positions".into(), value: "5".into() }));
        assert_eq!(parse("/mode live GO LIVE"), Action::Cmd(Command::SetMode { mode: "live".into(), confirmation: Some("GO LIVE".into()) }));
        assert_eq!(parse("/pause_leader alpha"), Action::Cmd(Command::PauseLeader { name: "alpha".into() }));
        assert_eq!(parse("/quiet"), Action::Notify(Some(NotifyLevel::CriticalOnly)));
        for bad in ["/withdraw all", "/transfer x", "/send 1 SOL"] {
            assert!(matches!(parse(bad), Action::Reply(_)), "{bad}");
        }
    }
    #[test]
    fn callbacks() {
        let pv = |id: &str, mint: &str| PositionView {
            lot_id: id.into(),
            leader_name: "a".into(),
            leader: "l".into(),
            mint: mint.into(),
            venue: mirror_common::types::Venue::PumpCurve,
            tokens: 1,
            decimals: 6,
            cost_sol: 0.1,
            value_sol: None,
            realized_sol: 0.0,
            unrealized_sol: None,
            opened_ms: 0,
            shadow: true,
        };
        let ps = vec![pv("L1", "M"), pv("L2", "N"), pv("L3", "M")];
        assert_eq!(callback("s|50|M", &ps).len(), 2);
        assert!(callback("s|500|M", &ps).is_empty());
        assert_eq!(callback("pl|alpha", &ps), vec![Command::PauseLeader { name: "alpha".into() }]);
        assert!(callback("x|y", &ps).is_empty());
    }
}
