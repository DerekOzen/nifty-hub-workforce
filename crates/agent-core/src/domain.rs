//! Reduces a browser address-bar value to its registrable domain using the Public Suffix List.
//!
//! `https://app.example.com/orders?id=42` becomes `example.com`. Anything that is not clearly an
//! http(s) address with a known public suffix returns `None`: we never guess.

/// The full host is kept only in memory, to match `excluded_domains` that name a subdomain.
/// Only `registrable` is ever stored or sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainInfo {
    pub host: String,
    pub registrable: String,
}

pub fn parse_address(raw: &str) -> Option<DomainInfo> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 4096 || s.chars().any(char::is_whitespace) {
        // Empty, absurdly long, or a search phrase typed into the omnibox.
        return None;
    }
    let with_scheme = if let Some(idx) = s.find("://") {
        let scheme = s[..idx].to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None; // chrome://, edge://, file://, view-source: and so on
        }
        s.to_string()
    } else {
        // Chromium hides the scheme. A scheme-less value never legitimately holds user info, so
        // `mailto:a@b.com` and friends are rejected rather than mistaken for a host.
        if s.contains('@') {
            return None;
        }
        format!("https://{s}")
    };
    let url = url::Url::parse(&with_scheme).ok()?;
    let host = match url.host()? {
        url::Host::Domain(d) => d.trim_end_matches('.').to_ascii_lowercase(),
        _ => return None, // IP addresses are never reduced or guessed
    };
    if !host.contains('.') {
        return None;
    }
    let d = psl::domain(host.as_bytes())?;
    if !d.suffix().is_known() {
        return None;
    }
    let registrable = std::str::from_utf8(d.as_bytes()).ok()?.to_string();
    Some(DomainInfo { host, registrable })
}

/// Normalises an `excluded_domains` entry, which an admin may have typed as a URL.
fn normalise_rule(rule: &str) -> String {
    let r = rule.trim().to_ascii_lowercase();
    let r = r.split("://").last().unwrap_or("").to_string();
    let r = r.split(['/', '?', '#']).next().unwrap_or("").to_string();
    let r = r.split(':').next().unwrap_or("").to_string();
    let r = r.trim_start_matches("*.").trim_start_matches('.').trim_end_matches('.');
    r.strip_prefix("www.").unwrap_or(r).to_string()
}

/// True when the current site matches an excluded domain, including its subdomains.
pub fn is_excluded(info: &DomainInfo, excluded: &[String]) -> bool {
    excluded.iter().map(|r| normalise_rule(r)).filter(|r| !r.is_empty()).any(|r| {
        info.host == r || info.host.ends_with(&format!(".{r}")) || info.registrable == r
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(s: &str) -> Option<String> {
        parse_address(s).map(|d| d.registrable)
    }

    #[test]
    fn acceptance_4_full_url_reduces_to_registrable_domain() {
        assert_eq!(reg("https://app.example.com/orders?id=42&token=abc").as_deref(), Some("example.com"));
    }

    #[test]
    fn scheme_less_chromium_values() {
        assert_eq!(reg("app.example.com/orders?id=42").as_deref(), Some("example.com"));
        assert_eq!(reg("google.com/search?q=hello").as_deref(), Some("google.com"));
        assert_eq!(reg("www.netbank.com.au").as_deref(), Some("netbank.com.au"));
        assert_eq!(reg("HTTPS://Mail.Google.COM/mail/u/0/").as_deref(), Some("google.com"));
        assert_eq!(reg("shop.example.co.uk:8443/cart").as_deref(), Some("example.co.uk"));
    }

    #[test]
    fn never_guesses() {
        for v in [
            "",
            "my secret password",
            "hello",
            "localhost:3000",
            "http://127.0.0.1/admin",
            "http://[::1]/",
            "chrome://settings",
            "edge://newtab",
            "file:///C:/Users/me/doc.pdf",
            "about:blank",
            "mailto:someone@example.com",
            "something.notarealtld",
            "view-source:https://example.com",
        ] {
            assert_eq!(reg(v), None, "{v}");
        }
    }

    #[test]
    fn user_info_is_not_the_host() {
        // Even if a value looks like credentials, only the host is used and nothing else is kept.
        assert_eq!(reg("https://user:pw@sub.example.org/x").as_deref(), Some("example.org"));
    }

    #[test]
    fn exclusions_cover_subdomains_and_messy_rules() {
        let i = parse_address("https://my.netbank.com.au/login").unwrap();
        assert!(is_excluded(&i, &["netbank.com.au".into()]));
        assert!(is_excluded(&i, &["https://www.netbank.com.au/".into()]));
        assert!(is_excluded(&i, &["my.netbank.com.au".into()]));
        assert!(!is_excluded(&i, &["other.netbank.com.au".into()]));
        assert!(!is_excluded(&i, &["bank.com.au".into()]));
        assert!(!is_excluded(&i, &["".into()]));
    }
}
