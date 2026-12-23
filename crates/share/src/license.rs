//! Offline terms for the selected edition.
//! Both GUI and CLI consume these embedded texts without network or filesystem access.

pub const LICENSE_VERSION: &str = env!("LIANYIN_LICENSE_VERSION");
pub const LOCAL_PREVIEW: bool = cfg!(feature = "local-preview");
pub const SOURCE_LICENSE: &str = env!("CARGO_PKG_LICENSE");

pub fn terms(language: &str) -> &'static str {
    if language.eq_ignore_ascii_case("zh-cn") {
        include_str!(concat!(env!("OUT_DIR"), "/terms-zh-cn.txt"))
    } else {
        include_str!(concat!(env!("OUT_DIR"), "/terms-en.txt"))
    }
}
