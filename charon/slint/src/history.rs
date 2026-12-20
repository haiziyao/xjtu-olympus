//! Desktop-only filters. Clearing a view never writes to the log archive.
use charon_runtime::logs::{Channel, Entry};
use chrono::{DateTime, Local, NaiveDate};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Period {
    #[default]
    All,
    Today,
    Yesterday,
    Date(NaiveDate),
}

impl Period {
    fn includes(self, started: &str) -> bool {
        let date = match self {
            Self::All => return true,
            Self::Today => Some(Local::now().date_naive()),
            // A local calendar day can span 23 or 25 hours.
            Self::Yesterday => Local::now().date_naive().pred_opt(),
            Self::Date(date) => Some(date),
        };
        DateTime::parse_from_rfc3339(started)
            .is_ok_and(|dt| Some(dt.with_timezone(&Local).date_naive()) == date)
    }
}

#[derive(Default)]
pub struct History {
    pub period: Period,
    // Request ids are process-local, and rows can arrive out of order.
    // Save identities, not indexes or full entries, across refreshes.
    hidden: HashMap<String, Vec<u64>>,
}

impl History {
    pub fn clear<'a>(&mut self, rows: impl IntoIterator<Item = &'a Entry>) {
        for entry in rows {
            let ids = self.hidden.entry(entry.started_utc.clone()).or_default();
            if !ids.contains(&entry.id) {
                ids.push(entry.id);
            }
        }
    }

    pub fn reset(&mut self) {
        self.hidden.clear();
    }

    pub fn matches(&self, entry: &Entry, term: &str, kind: &str) -> bool {
        let selected = match kind {
            "错误" => entry.error.is_some(),
            "直连" => entry.channel == Channel::Direct,
            "WebVPN" => entry.channel == Channel::WebVPN,
            "未选择" => entry.channel == Channel::Unresolved,
            _ => true,
        };
        if !selected
            || self
                .hidden
                .get(&entry.started_utc)
                .is_some_and(|ids| ids.contains(&entry.id))
            || !self.period.includes(&entry.started_utc)
        {
            return false;
        }
        let term = term.trim().to_lowercase();
        term.is_empty()
            || entry.domain.to_lowercase().contains(&term)
            || entry.path.to_lowercase().contains(&term)
            || entry
                .target
                .is_some_and(|addr| addr.to_string().contains(&term))
            || entry.listener.to_string().contains(&term)
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Stats {
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    pub avg_ms: u64,
    pub direct: usize,
    pub webvpn: usize,
    pub unresolved: usize,
}

/// Summarize the exact view passed by the caller, including failed request times.
pub fn stats<'a>(rows: impl IntoIterator<Item = &'a Entry>) -> Stats {
    let mut out = Stats::default();
    let mut elapsed = 0_u128;
    for entry in rows {
        out.total += 1;
        out.failed += usize::from(entry.error.is_some());
        elapsed += u128::from(entry.elapsed_ms);
        match entry.channel {
            Channel::Direct => out.direct += 1,
            Channel::WebVPN => out.webvpn += 1,
            Channel::Unresolved => out.unresolved += 1,
        }
    }
    out.success = out.total - out.failed;
    let n = out.total as u128;
    if n > 0 {
        out.avg_ms = ((elapsed + n / 2) / n) as u64;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn entry() -> Entry {
        Entry {
            id: 1,
            started_utc: "2026-04-03T10:12:15Z".into(),
            method: "GET".into(),
            domain: "chat.hub.xjtu.cn".into(),
            path: "/api/messages".into(),
            listener: "127.0.0.2:443".parse().unwrap(),
            channel: Channel::Direct,
            gateway: None,
            target: Some("10.12.4.8:8080".parse().unwrap()),
            scheme: Some("http".into()),
            status: Some(200),
            elapsed_ms: 20,
            response_bytes: 12,
            error: None,
        }
    }

    #[test]
    fn calendar_and_query_compose() {
        let mut view = History::default();
        let mut row = entry();
        let today = Local::now().date_naive();
        let yesterday = today.pred_opt().unwrap();
        for (day, period) in [(today, Period::Today), (yesterday, Period::Yesterday)] {
            let noon = Local
                .from_local_datetime(&day.and_hms_opt(12, 0, 0).unwrap())
                .unwrap();
            row.started_utc = noon.with_timezone(&Utc).to_rfc3339();
            view.period = period;
            assert!(view.matches(&row, " CHAT ", "直连"));
            assert!(!view.matches(&row, "chat", "错误"));
            assert!(!view.matches(&row, "/other", "直连"));
            view.period = Period::Date(day);
            assert!(view.matches(&row, "10.12.4.8", "全部通道"));
            view.period = Period::Date(day.pred_opt().unwrap());
            assert!(!view.matches(&row, "", ""));
        }
        row.started_utc.clear();
        assert!(!view.matches(&row, "", ""));
        view.period = Period::All;
        assert!(view.matches(&row, "/API", "直连"));
    }

    #[test]
    fn refresh_preserves_clear_without_hiding_new_entries() {
        let mut view = History::default();
        let row = entry();
        view.clear([&row]);
        let refreshed = row.clone();
        assert!(!view.matches(&refreshed, "", ""));
        let mut other = row.clone();
        other.id += 1;
        assert!(view.matches(&other, "", ""));
        other.id = row.id;
        other.started_utc = "2026-04-03T10:12:16Z".into();
        assert!(view.matches(&other, "", ""));
        view.reset();
        assert!(view.matches(&refreshed, "", ""));
    }

    #[test]
    fn counts_channels_errors_and_rounds_without_overflow() {
        let row = entry();
        let mut vpn = row.clone();
        vpn.channel = Channel::WebVPN;
        vpn.elapsed_ms = 21;
        let mut failed = row.clone();
        failed.channel = Channel::Unresolved;
        failed.error = Some("连接失败".into());
        failed.elapsed_ms = 30;
        assert_eq!(stats([]), Stats::default());
        assert_eq!(stats([&row, &vpn]).avg_ms, 21);
        assert_eq!(
            stats([&row, &vpn, &failed]),
            Stats {
                total: 3,
                success: 2,
                failed: 1,
                avg_ms: 24,
                direct: 1,
                webvpn: 1,
                unresolved: 1,
            }
        );
        vpn.elapsed_ms = u64::MAX;
        assert_eq!(stats([&vpn, &vpn]).avg_ms, u64::MAX);
    }
}
