//! Only the full edition embeds the website's personal-use terms.
use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    if env::var_os("CARGO_FEATURE_LOCAL_PREVIEW").is_some() {
        // Only the source exporter sets package.license, paired with the approved text.
        let id = env::var("CARGO_PKG_LICENSE").unwrap_or_default();
        let (version, zh, en) = if id.is_empty() {
            (
                "local-preview-pending".to_owned(),
                "涟音LianYin 单机预览版的自有源码许可待定。此快照未授予开源许可。第三方组件继续适用各自的许可。".to_owned(),
                "The license for original code in the 涟音LianYin local preview is pending. This snapshot grants no open-source license. Third-party licenses still apply.".to_owned(),
            )
        } else {
            let path = root.join("../../LICENSE");
            println!("cargo:rerun-if-changed={}", path.display());
            let text = fs::read_to_string(path).expect("read the local source license");
            assert!(!text.trim().is_empty(), "empty local source license");
            (format!("local-{id}"), text.clone(), text)
        };
        fs::write(out.join("terms-zh-cn.txt"), zh).expect("write local notice");
        fs::write(out.join("terms-en.txt"), en).expect("write local notice");
        println!("cargo:rustc-env=LIANYIN_LICENSE_VERSION={version}");
        return;
    }
    let mut version = None;
    for (locale, heading) in [("zh-cn", "## 使用条款 {#terms}"), ("en", "## Terms of Use {#terms}")] {
        let path = root.join(format!("../../website/{locale}/legal.md"));
        println!("cargo:rerun-if-changed={}", path.display());
        let source = fs::read_to_string(path).expect("reviewed legal page must be available");
        let (_, section) = source.split_once(heading).expect("terms heading");
        let (section, _) = section.split_once("<h2 id=\"privacy\">").expect("privacy boundary");
        let (_, marker) = section
            .split_once("<!-- license-version: ")
            .expect("license version marker");
        let (current, _) = marker.split_once(" -->").expect("license version end");
        assert!(!current.is_empty() && current.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'));
        if let Some(previous) = &version {
            assert_eq!(previous, current, "bilingual license versions must agree");
        } else {
            version = Some(current.to_string());
        }
        // This section uses headings, emphasis and links only. Keep readable link
        // destinations, including absolute URLs for site-local references.
        let mut text = String::new();
        for line in section.lines() {
            if line.starts_with("<!--") {
                continue;
            }
            let line = line.trim_start_matches('#').trim_start().replace("**", "");
            let mut rest = line.as_str();
            while let Some(start) = rest.find('[') {
                text.push_str(&rest[..start]);
                let link = &rest[start + 1..];
                let Some((label, target)) = link.split_once("](") else {
                    panic!("unsupported bracket markup in reviewed terms");
                };
                let (url, tail) = target.split_once(')').expect("link closing bracket");
                text.push_str(label);
                text.push_str(" (");
                if url.starts_with('#') {
                    text.push_str(&format!("https://lianyin.eztools.fun/{locale}/legal"));
                } else if url.starts_with('/') {
                    text.push_str("https://lianyin.eztools.fun");
                }
                text.push_str(url);
                text.push(')');
                rest = tail;
            }
            text.push_str(rest);
            text.push('\n');
        }
        fs::write(out.join(format!("terms-{locale}.txt")), text.trim()).expect("write bundled terms");
    }
    println!(
        "cargo:rustc-env=LIANYIN_LICENSE_VERSION={}",
        version.expect("bilingual terms")
    );
}
