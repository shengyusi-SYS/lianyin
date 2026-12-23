//! Stable external entries for public website and legal information.

pub(crate) const WEBSITE_URL: &str = "https://lianyin.eztools.fun/";

pub(crate) const PRIVACY_POLICY_URL: &str = "https://lianyin.eztools.fun/legal#privacy";
pub(crate) const LEGAL_URL: &str = "https://lianyin.eztools.fun/legal";

pub(crate) fn open_privacy_policy() -> Result<(), String> {
    open_public_page(PRIVACY_POLICY_URL)
}

pub(crate) fn open_public_page(url: &str) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        lianyin_device_name::open_android_external_url(url)
    }

    #[cfg(not(target_os = "android"))]
    {
        webbrowser::open(url).map_err(|error| format!("failed to open public page: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_policy_url_uses_the_public_https_legal_entry() {
        let url = url::Url::parse(PRIVACY_POLICY_URL).expect("privacy policy URL must be valid");
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("lianyin.eztools.fun"));
        assert_eq!(url.path(), "/legal");
        assert_eq!(url.fragment(), Some("privacy"));
    }
}
