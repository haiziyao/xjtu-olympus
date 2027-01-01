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
        Regex::new(r"(?s)^\s*eval\s*\(\s*vpn_rewrite_js\s*\(\s*\(\s*function\s*\(\s*\)\s*\{([^{}]*)\}\s*\)\s*(?:\.toString\(\)|\(\))?\s*\)\s*\)\s*;?\s*$").unwrap()
    });
    // WebVPN serializes the handler body and returns its result through vpn_return.
    // Match the complete wrapper, including slice bounds and rewrite mode.
    static RETURN_WRAP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?s)^\s*var\s+vpn_return\s*;\s*eval\s*\(\s*vpn_rewrite_js\s*\(\s*",
            r"\(\s*function\s*\(\s*\)\s*\{([^{}]*)\}\s*\)\s*\.toString\(\)",
            r"\.slice\(\s*14\s*,\s*-2\s*\)\s*,\s*2\s*\)\s*\)\s*;\s*return\s+vpn_return\s*;?\s*$",
        ))
        .unwrap()
    });
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\s*(?:return\s+)?showConfirmModal\s*\(\s*(?:'[^']*'|"[^"]*")\s*,\s*(?:'([a-z0-9]+)'|"([a-z0-9]+)")\s*,\s*(?:'([0-9]{1,20})'|"([0-9]{1,20})"|([0-9]{1,20}))\s*\)\s*;?\s*$"#).unwrap()
    });
    let inner = WRAP
        .captures(raw)
        .or_else(|| RETURN_WRAP.captures(raw))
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
    Some((kind, c.get(3).or(c.get(4)).or(c.get(5))?.as_str().into()))
}

fn library_link(href: &str) -> Option<url::Url> {
    // Root-relative gateway links must be resolved on the gateway before decoding.
    let base =
        if href.starts_with("/http-") || href.starts_with("/https/") || href.starts_with("/https-")
        {
            url::Url::parse(crate::endpoints::WEBVPN).ok()?
        } else {
            url::Url::parse(BASE).ok()?.join(MY).ok()?
        };
    let link = crate::webvpn::decode(&base.join(href).ok()?).ok()?;
    crate::http::origin_is(&link, BASE).then_some(link)
}

// Never follow page links. Reconstruct only the exact management request
// accepted by the same single-send path as modal controls.
fn management_link(href: &str) -> Option<(Operation, String)> {
    let href = href.trim();
    if let Some(js) = href.strip_prefix("javascript:") {
        return handler(js);
    }
    let link = library_link(href)?;
    if link.path() != MY
        || link.fragment().is_some()
        || !link.username().is_empty()
        || link.password().is_some()
    {
        return None;
    }
    let mut op = None;
    let mut id = None;
    for (key, value) in link.query_pairs() {
        if key == "ri"
            && id.is_none()
            && (1..=20).contains(&value.len())
            && value.bytes().all(|b| b.is_ascii_digit())
        {
            id = Some(value.into_owned());
        } else if op.is_none() && value == "1" {
            op = Some(
                [
                    Operation::Cancel,
                    Operation::Checkin,
                    Operation::Leave,
                    Operation::Return,
                ]
                .into_iter()
                .find(|o| o.param() == key)?,
            );
        } else {
            return None;
        }
    }
    Some((op?, id?))
}

fn change_link(href: &str) -> bool {
    let Some(u) = library_link(href) else {
        return false;
    };
    matches!(u.path(), "/updateseat" | "/updateseat/")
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
        let control = if raw.trim().is_empty() && el.value().name() == "a" {
            el.attr("href").and_then(management_link)
        } else {
            handler(raw)
        };
        if let Some((op, id)) = control {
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
