//! Pure matching engine between ledger services and cached Vaultwarden items.
use crate::service::host_of;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchStrength {
    /// Exact website host / registered domain match or normalized name exact match.
    Confirmed,
    /// Corporate suffix / punctuation / whitespace normalized match or substring variant.
    Suggested,
}

const TWO_LEVEL_SUFFIXES: &[&str] = &[
    "co.jp", "ne.jp", "or.jp", "go.jp", "ac.jp", "ed.jp", "gr.jp", "lg.jp", "co.uk", "org.uk",
    "ac.uk", "gov.uk", "com.au", "net.au", "org.au", "co.nz", "co.kr", "com.cn", "com.tw",
    "com.hk", "com.sg", "com.br", "com.mx", "co.in",
];

/// Extract the registrable domain (eTLD+1) from a lowercased hostname without `www.`.
#[must_use]
pub fn registrable_domain(host: &str) -> Option<String> {
    if host.starts_with('[') || host.ends_with(']') {
        return None;
    }
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() < 2 {
        return None;
    }
    // IPv4 address: all labels are digits.
    if labels.iter().all(|l| l.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if TWO_LEVEL_SUFFIXES.contains(&last_two.as_str()) {
        if labels.len() >= 3 {
            Some(format!("{}.{last_two}", labels[labels.len() - 3]))
        } else {
            None
        }
    } else {
        Some(last_two)
    }
}

/// Normalize full-width ASCII, case, and whitespace.
#[must_use]
pub fn normalize_name(name: &str) -> String {
    let converted: String = name
        .chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(u32::from(c) - 0xFEE0).unwrap_or(c),
            other => other,
        })
        .collect();
    let lower = converted.to_lowercase();
    lower.split_whitespace().collect::<Vec<_>>().join(" ")
}

const JP_CORP_MARKERS: &[&str] = &[
    "特定非営利活動法人",
    "一般社団法人",
    "一般財団法人",
    "公益社団法人",
    "公益財団法人",
    "独立行政法人",
    "株式会社",
    "有限会社",
    "合同会社",
    "合資会社",
    "合名会社",
    "医療法人",
    "学校法人",
    "宗教法人",
    "npo法人",
    "(株)",
    "㈱",
    "(有)",
    "㈲",
    "(同)",
];

const EN_CORP_TOKENS: &[&str] = &[
    "inc",
    "corp",
    "corporation",
    "co",
    "ltd",
    "llc",
    "gmbh",
    "kk",
    "plc",
    "company",
];

/// Strip corporate entity markers, punctuation, and whitespace for fuzzy variant matching.
#[must_use]
pub fn compact_name(name: &str) -> String {
    let mut text = normalize_name(name);
    for marker in JP_CORP_MARKERS {
        text = text.replace(marker, " ");
    }

    // Split on whitespace and punctuation while keeping Japanese prolonged sound mark (ー).
    let mut out = String::new();
    let mut token = String::new();
    let flush = |tok: &mut String, dest: &mut String| {
        if !tok.is_empty() {
            if !EN_CORP_TOKENS.contains(&tok.as_str()) {
                dest.push_str(tok);
            }
            tok.clear();
        }
    };

    for c in text.chars() {
        if c.is_alphanumeric() || c == 'ー' {
            token.push(c);
        } else {
            flush(&mut token, &mut out);
        }
    }
    flush(&mut token, &mut out);
    out
}

/// Classify the relationship between a service and a Vaultwarden item.
#[must_use]
pub fn classify_match(
    service_name: &str,
    service_website_url: Option<&str>,
    vault_name: &str,
    vault_uris: &[String],
) -> Option<MatchStrength> {
    // 1. Website host or registered domain match -> Confirmed
    if let Some(svc_host) = service_website_url.and_then(host_of) {
        let svc_reg = registrable_domain(&svc_host);
        for uri in vault_uris {
            if let Some(v_host) = host_of(uri) {
                if svc_host == v_host {
                    return Some(MatchStrength::Confirmed);
                }
                if svc_reg.is_some() && svc_reg == registrable_domain(&v_host) {
                    return Some(MatchStrength::Confirmed);
                }
            }
        }
    }

    // 2. Normalized name exact match -> Confirmed
    let sn = normalize_name(service_name);
    let vn = normalize_name(vault_name);
    if !sn.is_empty() && sn == vn {
        return Some(MatchStrength::Confirmed);
    }

    // 3. Corporate-stripped / compact name match or substring -> Suggested
    let sc = compact_name(service_name);
    let vc = compact_name(vault_name);
    if sc.is_empty() || vc.is_empty() {
        return None;
    }
    if sc == vc {
        return Some(MatchStrength::Suggested);
    }

    let (shorter, longer) = if sc.chars().count() <= vc.chars().count() {
        (sc.as_str(), vc.as_str())
    } else {
        (vc.as_str(), sc.as_str())
    };
    let shorter_len = shorter.chars().count();
    let has_non_ascii = shorter.chars().any(|c| !c.is_ascii());
    let long_enough = shorter_len >= 3 || (has_non_ascii && shorter_len >= 2);
    if long_enough && longer.contains(shorter) {
        return Some(MatchStrength::Suggested);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrable_domain_handles_single_and_two_level_tlds() {
        assert_eq!(
            registrable_domain("accounts.example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            registrable_domain("login.bank.co.jp").as_deref(),
            Some("bank.co.jp")
        );
        assert_eq!(registrable_domain("localhost"), None);
        assert_eq!(registrable_domain("127.0.0.1"), None);
        assert_eq!(registrable_domain("[::1]"), None);
    }

    #[test]
    fn host_and_registered_domain_confirm_match() {
        assert_eq!(
            classify_match(
                "Example Mobile",
                Some("https://www.example.com/"),
                "Totally Different Title",
                &["https://accounts.example.com".into()]
            ),
            Some(MatchStrength::Confirmed)
        );
        assert_eq!(
            classify_match(
                "Sample Bank",
                Some("https://www.samplebank.co.jp/"),
                "Personal Login",
                &["https://direct.samplebank.co.jp".into()]
            ),
            Some(MatchStrength::Confirmed)
        );
    }

    #[test]
    fn normalized_name_exact_match_confirms() {
        assert_eq!(
            classify_match("　Ｅｘａｍｐｌｅ   Power ", None, "example power", &[]),
            Some(MatchStrength::Confirmed)
        );
    }

    #[test]
    fn corporate_markers_and_variants_suggest() {
        assert_eq!(
            classify_match("株式会社サンプル電力", None, "サンプル電力", &[]),
            Some(MatchStrength::Suggested)
        );
        assert_eq!(
            classify_match("Example Cloud, Inc.", None, "Example-Cloud", &[]),
            Some(MatchStrength::Suggested)
        );
        assert_eq!(
            classify_match("サンプル電力", None, "サンプル電力 マイページ (個人)", &[]),
            Some(MatchStrength::Suggested)
        );
    }

    #[test]
    fn short_or_unrelated_names_do_not_match() {
        assert_eq!(classify_match("AB", None, "ABC Bank", &[]), None);
        assert_eq!(
            classify_match("Example Water", None, "Example Power", &[]),
            None
        );
    }
}
