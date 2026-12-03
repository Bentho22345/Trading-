//! Event → Telegram card (HTML parse mode). Pure functions, tested.
//! HTML escaping of &, <, > follows the Bot API HTML style. TODO_VERIFY
//! against core.telegram.org/bots/api#html-style (unreadable from the
//! build environment).
use mirror_common::config::NotifyLevel;
use mirror_common::events::{AlertLevel, BusEvent, FillReport, PositionView, StatusSnapshot};
use mirror_common::types::Side;

#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    pub text: String,
    /// Callback data (kept ≤ 64 bytes: TODO_VERIFY limit).
    pub data: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub text: String,
    pub buttons: Vec<Vec<Button>>,
    pub critical: bool,
}

pub const CALLBACK_MAX: usize = 64;

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn short(s: &str) -> String {
    if s.len() > 12 {
        format!("{}…{}", &s[..4], &s[s.len() - 4..])
    } else {
        s.to_string()
    }
}

fn sol(v: f64) -> String {
    format!("{v:.4} SOL")
}

fn venue_name(f: &FillReport) -> &'static str {
    f.venue.display()
}

fn fill_card(f: &FillReport) -> Card {
    let tag = if f.shadow { " (shadow)" } else { "" };
    let text = match f.side {
        Side::Buy => {
            let same = match f.slot_delta {
                Some(d) if d <= 0 => " ⚡ same-slot".to_string(),
                Some(d) => format!(" (+{d} slot)"),
                None => String::new(),
            };
            format!(
                "🟢 <b>BUY MIRRORED</b>{tag}  •  leader: {}\n<code>{}</code> ({}{})\nLeader: {} ({:.1}% of bal) @ slot {}\nMe:     {} ({:.1}% of B){}{}\nDetect→send {} | src: {} | entry Δ {}\nFees: {} ({:.1}%)",
                esc(&f.leader_name),
                esc(&f.mint),
                venue_name(f),
                if f.routed { ", routed" } else { "" },
                sol(f.leader_sol),
                f.leader_fraction * 100.0,
                f.leader_slot,
                sol(f.my_sol),
                f.my_fraction * 100.0,
                f.my_slot.map(|s| format!(" @ slot {s}")).unwrap_or_default(),
                same,
                f.detect_to_send_us.map(|u| format!("{:.1} ms", u as f64 / 1000.0)).unwrap_or("–".into()),
                f.source.as_str(),
                f.entry_delta_pct.map(|d| format!("{d:+.1}%")).unwrap_or("–".into()),
                sol(f.fees_sol),
                f.fee_ratio * 100.0
            )
        }
        Side::Sell => format!(
            "🔴 <b>SELL MIRRORED</b>{tag}  •  {}\n<code>{}</code>  held {}\nPnL: {}{}\nExit slot Δ: {}",
            if f.full_exit { "leader exited 100%".to_string() } else { format!("leader sold {:.0}%", f.leader_fraction * 100.0) },
            esc(&f.mint),
            f.hold_secs.map(|s| format!("{}m{:02}s", s / 60, s % 60)).unwrap_or("–".into()),
            match (f.pnl_sol, f.pnl_pct) {
                (Some(p), Some(q)) => format!("{p:+.4} SOL ({q:+.1}%)"),
                _ => "–".into(),
            },
            f.leader_pnl_pct.map(|l| format!("  | leader PnL on same lot: {l:+.1}%")).unwrap_or_default(),
            f.slot_delta.map(|d| format!("{d:+}")).unwrap_or("–".into())
        ),
    };
    let mut buttons = vec![];
    if f.side == Side::Buy {
        let mk = |label: &str, pct: u32| Button { text: label.into(), data: format!("s|{pct}|{}", f.mint) };
        buttons.push(vec![mk("Sell 50%", 50), mk("Sell 100%", 100)]);
        let pl = format!("pl|{}", f.leader_name);
        if pl.len() <= CALLBACK_MAX {
            buttons.push(vec![Button { text: "Pause leader".into(), data: pl }]);
        }
    }
    Card { text, buttons, critical: false }
}

/// Card for an event at a notify level; None = don't send.
pub fn card(e: &BusEvent, level: NotifyLevel) -> Option<Card> {
    use NotifyLevel::*;
    let c = match e {
        BusEvent::Filled(f) => {
            let ok = match level {
                All | TradesOnly => true,
                ExitsAndAlerts => f.side == Side::Sell,
                CriticalOnly => false,
            };
            if !ok {
                return None;
            }
            fill_card(f)
        }
        BusEvent::Skipped { leader_name, mint, side, reason, detail, .. } => {
            if level != All {
                return None;
            }
            Card {
                text: format!(
                    "⚠️ <b>SKIPPED</b> {} {} <code>{}</code>\n{}{}",
                    esc(leader_name),
                    side.as_str(),
                    esc(&short(mint)),
                    esc(reason),
                    if detail.is_empty() { String::new() } else { format!(": {}", esc(detail)) }
                ),
                buttons: vec![],
                critical: false,
            }
        }
        BusEvent::Failed { leader_name, mint, side, reason, .. } => {
            if level == CriticalOnly {
                return None;
            }
            Card { text: format!("❌ <b>FAILED</b> {} {} <code>{}</code>\n{}", esc(leader_name), side.as_str(), esc(&short(mint)), esc(reason)), buttons: vec![], critical: false }
        }
        BusEvent::Alert { level: al, title, detail } => {
            let critical = *al == AlertLevel::Critical;
            if !critical && matches!(level, CriticalOnly) {
                return None;
            }
            if *al == AlertLevel::Info && matches!(level, TradesOnly) {
                return None;
            }
            let icon = match al {
                AlertLevel::Critical => "🚨 <b>CRITICAL</b>",
                AlertLevel::Warn => "⚠️",
                AlertLevel::Info => "ℹ️",
            };
            Card { text: format!("{icon} {}\n{}", esc(title), esc(detail)), buttons: vec![], critical }
        }
        BusEvent::ConfigChanged { key, old, new, actor } => {
            Card { text: format!("⚙️ <b>Config changed</b> {}: {} → {} (by {})", esc(key), esc(old), esc(new), esc(actor)), buttons: vec![], critical: true }
        }
        _ => return None,
    };
    Some(c)
}

pub fn status_text(s: &StatusSnapshot) -> String {
    let mut t = format!(
        "<b>MIRROR</b> {} | {}\nbankroll {} | free {}\nopen {} | today {} | uPnL {}\nslot {} | up {}m",
        s.run_mode.to_uppercase(),
        if s.killed {
            "KILLED"
        } else if s.buys_paused {
            "BUYS PAUSED"
        } else {
            "running"
        },
        sol(s.bankroll_sol),
        sol(s.free_sol),
        s.open_positions,
        sol(s.realized_today_sol),
        sol(s.unrealized_sol),
        s.slot,
        s.uptime_secs / 60
    );
    for src in &s.sources {
        t.push_str(&format!("\n{} {} lag {} wins {}/{}", if src.healthy { "✅" } else { "❌" }, esc(&src.source), src.lag_slots, src.wins, src.arrivals));
    }
    t
}

pub fn positions_text(ps: &[PositionView]) -> String {
    if ps.is_empty() {
        return "No open positions.".into();
    }
    ps.iter()
        .map(|p| {
            format!(
                "{} <code>{}</code> {} | cost {} | uPnL {}{}",
                esc(&p.lot_id),
                esc(&short(&p.mint)),
                esc(&p.leader_name),
                sol(p.cost_sol),
                p.unrealized_sol.map(sol).unwrap_or("–".into()),
                if p.shadow { " (shadow)" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn leaders_text(s: &StatusSnapshot) -> String {
    if s.leaders.is_empty() {
        return "No leaders.".into();
    }
    s.leaders.iter().map(|l| format!("{} {} ×{} copies {} PnL {}", if l.paused { "⏸" } else { "▶️" }, esc(&l.name), l.w_mult, l.copies, sol(l.our_pnl_sol))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_common::types::{SourceKind, Venue};

    fn fill(side: Side) -> FillReport {
        FillReport {
            shadow: false,
            side,
            leader_name: "Alpha#3".into(),
            leader: "L".into(),
            mint: "7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU".into(),
            venue: Venue::PumpCurve,
            routed: false,
            leader_sol: 1.2,
            leader_fraction: 0.08,
            my_sol: 0.16,
            my_tokens: 1,
            token_decimals: 6,
            my_fraction: 0.08,
            bankroll_sol: 2.0,
            leader_slot: 312004118,
            my_slot: Some(312004118),
            slot_delta: Some(0),
            detect_to_send_us: Some(1400),
            source: SourceKind::Shreds,
            entry_delta_pct: Some(0.9),
            fees_sol: 0.0011,
            fee_ratio: 0.007,
            leader_sig: "s".into(),
            my_sig: None,
            pnl_sol: Some(0.084),
            pnl_pct: Some(52.5),
            leader_pnl_pct: Some(61.0),
            hold_secs: Some(252),
            full_exit: true,
        }
    }

    #[test]
    fn buy_card_matches_spec_shape() {
        let c = card(&BusEvent::Filled(fill(Side::Buy)), NotifyLevel::All).unwrap();
        assert!(c.text.contains("BUY MIRRORED") && c.text.contains("same-slot") && c.text.contains("1.4 ms") && c.text.contains("+0.9%"));
        assert!(c.buttons.iter().flatten().all(|b| b.data.len() <= CALLBACK_MAX));
        let s = card(&BusEvent::Filled(fill(Side::Sell)), NotifyLevel::ExitsAndAlerts).unwrap();
        assert!(s.text.contains("held 4m12s") && s.text.contains("+52.5%") && s.text.contains("+61.0%"));
        assert!(card(&BusEvent::Filled(fill(Side::Buy)), NotifyLevel::ExitsAndAlerts).is_none());
    }

    #[test]
    fn levels_and_escaping() {
        let crit = BusEvent::Alert { level: AlertLevel::Critical, title: "Feed <down>".into(), detail: "a & b".into() };
        let c = card(&crit, NotifyLevel::CriticalOnly).unwrap();
        assert!(c.critical && c.text.contains("Feed &lt;down&gt;") && c.text.contains("a &amp; b"));
        let skip = BusEvent::Skipped { leader_name: "<b>x</b>".into(), mint: "m".into(), side: Side::Buy, reason: "MAYHEM_COIN".into(), detail: String::new(), leader_sig: String::new() };
        assert!(card(&skip, NotifyLevel::TradesOnly).is_none());
        assert!(!card(&skip, NotifyLevel::All).unwrap().text.contains("<b>x</b>"));
    }
}
