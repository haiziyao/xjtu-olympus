use super::*;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation {
    Cancel,
    Checkin,
    Leave,
    Return,
}

impl Operation {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Checkin => "checkin",
            Self::Leave => "leave",
            Self::Return => "return",
        }
    }
    pub(super) fn param(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Checkin => "firstruguan",
            Self::Leave => "midleave",
            Self::Return => "midreturn",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Controls {
    pub(super) ids: BTreeMap<Operation, String>,
    pub(super) change: bool,
    pub(super) unreadable: bool,
}

// Parse the single school call inside the known WebVPN wrapper. Never run page code.
fn handler(raw: &str) -> Option<(Operation, String)> {
    static WRAP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)^\s*eval\(\s*vpn_rewrite_js\(\s*\(\s*function\s*\(\s*\)\s*\{([^{}]*)\}\s*\)\s*\)\s*\)\s*;?\s*$").unwrap()
    });
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\s*showConfirmModal\(\s*(?:'[^']*'|"[^"]*")\s*,\s*(?:'([a-z0-9]+)'|"([a-z0-9]+)")\s*,\s*(?:'([0-9]{1,20})'|"([0-9]{1,20})")\s*\)\s*;?\s*$"#).unwrap()
    });
    let inner = WRAP
        .captures(raw)
        .and_then(|c| c.get(1))
        .map_or(raw, |m| m.as_str());
    let c = CALL.captures(inner)?;
    let kind = match c.get(1).or(c.get(2))?.as_str() {
        "cancel" => Operation::Cancel,
        "ruguan1" => Operation::Checkin,
        "leave" => Operation::Leave,
        "return" => Operation::Return,
        _ => return None,
    };
    Some((kind, c.get(3).or(c.get(4))?.as_str().into()))
}

fn change_link(href: &str) -> bool {
    let Ok(base) = url::Url::parse(BASE) else {
        return false;
    };
    let Ok(link) = base.join(href) else {
        return false;
    };
    let Ok(u) = crate::webvpn::decode(&link) else {
        return false;
    };
    crate::http::origin_is(&u, BASE)
        && matches!(u.path(), "/updateseat" | "/updateseat/")
        && u.query().is_none()
        && u.fragment().is_none()
}

pub(super) fn parse(card: scraper::ElementRef<'_>) -> Result<Controls> {
    let mut out = Controls::default();
    let disabled =
        Selector::parse("[disabled], .disabled, [aria-disabled=true], [hidden], .notwell").unwrap();
    for el in card.select(&Selector::parse("a,button,[onclick]").unwrap()) {
        if disabled.matches(&el)
            || el
                .ancestors()
                .filter_map(scraper::ElementRef::wrap)
                .any(|a| disabled.matches(&a))
        {
            continue;
        }
        let label = el.text().collect::<String>();
        let raw = el.attr("onclick").unwrap_or_default();
        if let Some((op, id)) = handler(raw) {
            if out.ids.values().any(|old| old != &id) {
                return Err("LibraryUnknown");
            }
            out.ids.insert(op, id);
        } else if el.attr("href").is_some_and(change_link) {
            out.change = true
        } else if raw.contains("showConfirmModal")
            || ["取消预约", "签到", "中途离开", "中途返回", "换座"]
                .iter()
                .any(|text| label.contains(text))
        {
            out.unreadable = true;
        }
    }
    Ok(out)
}
