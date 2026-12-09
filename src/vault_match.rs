//! Pure matching engine between ledger services and cached Vaultwarden items.
use std::net::Ipv4Addr;

use crate::service::host_of;
pub use crate::service::registrable_domain;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchStrength {
    /// Exact website host / registered domain match or normalized name exact match.
    Confirmed,
    /// Corporate suffix / punctuation / whitespace normalized match or substring variant.
    Suggested,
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
    let has_non_ascii = !shorter.is_ascii();
    let long_enough = shorter_len >= 3 || (has_non_ascii && shorter_len >= 2);
    if long_enough && longer.contains(shorter) {
        return Some(MatchStrength::Suggested);
    }

    None
}

const LOCAL_HOST_SUFFIXES: &[&str] = &[
    ".localhost",
    ".local",
    ".lan",
    ".home",
    ".home.arpa",
    ".internal",
    ".localdomain",
    ".intranet",
    ".corp",
    ".ts.net",
    ".nip.io",
    ".sslip.io",
    ".invalid",
];

const NON_SERVICE_EN_PHRASES: &[&str] = &[
    "api token",
    "api key",
    "access token",
    "personal access token",
    "bearer token",
    "bot token",
    "auth token",
    "dev token",
    "refresh token",
    "webhook secret",
    "client secret",
    "oauth secret",
    "secret key",
    "signing key",
    "ssh key",
    "gpg key",
    "pgp key",
    "private key",
    "public key",
    "deploy key",
    "recovery code",
    "backup code",
    "app password",
    "service account",
    "basic auth",
    "wi-fi",
    "local dev",
    "dev server",
    "test account",
];

const NON_SERVICE_EN_TOKENS: &[&str] = &[
    "token",
    "pat",
    "apikey",
    "totp",
    "ssh",
    "htpasswd",
    "htaccess",
    "wifi",
    "ssid",
    "nas",
    "proxmox",
    "pve",
    "idrac",
    "ipmi",
    "bmc",
    "esxi",
    "localhost",
];

const NON_SERVICE_JA_MARKERS: &[&str] = &[
    "apiキー",
    "apiトークン",
    "アクセストークン",
    "開発用トークン",
    "トークン",
    "シークレット",
    "秘密鍵",
    "ssh鍵",
    "リカバリーコード",
    "バックアップコード",
    "アプリパスワード",
    "ルーター",
    "無線lan",
    "ローカル",
    "開発用",
    "検証用",
    "テスト用",
];

/// Return true when a lowercased host points to a local, private, intranet, or raw IP target.
#[must_use]
pub fn is_local_or_private_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return true;
    }
    if host == "localhost" {
        return true;
    }
    if host.starts_with('[') && host.ends_with(']') {
        return true;
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    if !host.contains('.') {
        return true;
    }
    LOCAL_HOST_SUFFIXES
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

fn contains_ipv4_literal(text: &str) -> bool {
    for part in text.split(|c: char| !c.is_ascii_digit() && c != '.') {
        if part.parse::<Ipv4Addr>().is_ok() {
            return true;
        }
    }
    false
}

fn contains_en_phrase(normalized: &str, phrase: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = normalized[start..].find(phrase) {
        let abs = start + pos;
        let end = abs + phrase.len();
        let before_ok = normalized[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let after_ok = normalized[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn has_non_service_name(name: &str, has_public_uri: bool) -> bool {
    let normalized = normalize_name(name);
    if normalized.is_empty() {
        return true;
    }
    if NON_SERVICE_JA_MARKERS
        .iter()
        .any(|marker| normalized.contains(marker))
    {
        return true;
    }
    if NON_SERVICE_EN_PHRASES
        .iter()
        .any(|phrase| contains_en_phrase(&normalized, phrase))
    {
        return true;
    }
    for token in normalized.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !token.is_empty() && NON_SERVICE_EN_TOKENS.contains(&token) {
            return true;
        }
    }
    if !has_public_uri && contains_ipv4_literal(&normalized) {
        return true;
    }
    false
}

/// Return true when a cached Vaultwarden item looks like a non-service entry
/// (local IP/LAN host, dev token, API key, SSH/recovery secret, router/Wi-Fi, etc.).
#[must_use]
pub fn is_non_service_vault_item(name: &str, uris: &[String]) -> bool {
    let mut has_any_uri = false;
    let mut has_public_uri = false;
    for uri in uris {
        has_any_uri = true;
        if let Some(host) = host_of(uri)
            && !is_local_or_private_host(&host)
        {
            has_public_uri = true;
        }
    }
    if has_any_uri && !has_public_uri {
        return true;
    }
    has_non_service_name(name, has_public_uri)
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

    #[test]
    fn local_and_private_hosts_are_detected() {
        for host in [
            "localhost",
            "app.localhost",
            "127.0.0.1",
            "192.168.1.1",
            "10.0.0.5",
            "172.16.0.10",
            "100.64.1.20",
            "[::1]",
            "[fe80::1]",
            "homeserver",
            "nas.local",
            "router.lan",
            "pve.home.arpa",
            "grafana.internal",
            "box.ts.net",
        ] {
            assert!(
                is_local_or_private_host(host),
                "expected local/private host: {host}"
            );
        }
        for host in [
            "smbc.co.jp",
            "amazon.co.jp",
            "github.com",
            "service001.example",
            "accounts.google.com",
        ] {
            assert!(
                !is_local_or_private_host(host),
                "expected public web host: {host}"
            );
        }
    }

    #[test]
    fn non_service_vault_items_exclude_local_ips_and_dev_tokens() {
        assert!(is_non_service_vault_item(
            "Home Router",
            &["http://192.168.1.1".into()]
        ));
        assert!(is_non_service_vault_item(
            "Local Dev App",
            &["http://localhost:3000".into()]
        ));
        assert!(is_non_service_vault_item(
            "Home NAS",
            &["https://nas.local:5001".into()]
        ));
        assert!(is_non_service_vault_item(
            "Tailscale Box",
            &["http://box.ts.net:8080".into()]
        ));
        assert!(is_non_service_vault_item(
            "GitHub Personal Access Token",
            &["https://github.com".into()]
        ));
        assert!(is_non_service_vault_item(
            "Cloudflare API Key",
            &["https://dash.cloudflare.com".into()]
        ));
        assert!(is_non_service_vault_item("開発用トークン (staging)", &[]));
        assert!(is_non_service_vault_item("自宅 Wi-Fi ルーター", &[]));
        assert!(is_non_service_vault_item("10.0.0.12 admin", &[]));
        assert!(is_non_service_vault_item("Server SSH Key", &[]));
    }

    #[test]
    fn non_service_classifier_keeps_major_web_services() {
        assert!(!is_non_service_vault_item(
            "三井住友銀行",
            &["https://www.smbc.co.jp".into()]
        ));
        assert!(!is_non_service_vault_item(
            "Amazon",
            &["https://www.amazon.co.jp".into()]
        ));
        assert!(!is_non_service_vault_item(
            "GitHub",
            &["https://github.com".into()]
        ));
        assert!(!is_non_service_vault_item(
            "Patreon",
            &["https://www.patreon.com".into()]
        ));
        // Services without HTTP URIs (e.g. mobile-app-only entries) remain candidates unless name is non-service.
        assert!(!is_non_service_vault_item("東京ガス", &[]));
        assert!(!is_non_service_vault_item("サンプル電力", &[]));
    }
}
