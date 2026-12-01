//! 公共版本索引与 Tauri 清单的边界；不接受前端提供的下载地址。
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const RELEASES: &str = "https://github.com/bgluminous/my-ai-assistant/releases";
pub const REGISTRY: &str = "https://raw.githubusercontent.com/bgluminous/open-source-registry/main";
pub const PRICING_PAGE: &str = "https://github.com/bgluminous/open-source-registry/blob/main/resources/my-ai-assistant/pricing.json";
pub const START_DELAY_SECS: u64 = 30;
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub project_code: String,
    pub platform_code: String,
    pub version: String,
    pub version_code: u32,
    pub changelog: Option<String>,
    pub download_url: Option<String>,
    pub extra: Option<Value>,
    pub force_update: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryVersion {
    pub version: String,
    pub version_code: u32,
}

pub fn validate_history(mut versions: Vec<HistoryVersion>) -> Result<Vec<HistoryVersion>, &'static str> {
    if versions.iter().any(|v| version_code(&v.version) != Some(v.version_code)) {
        return Err("index_version");
    }
    versions.sort_by_key(|v| std::cmp::Reverse(v.version_code));
    if versions.windows(2).any(|pair| pair[0].version_code == pair[1].version_code) {
        return Err("index_version");
    }
    Ok(versions)
}

pub fn version_code(version: &str) -> Option<u32> {
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 3 { return None; }
    let mut nums = [0u32; 3];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums[i] = part.parse().ok()?;
        if nums[i] > 99 { return None; }
    }
    Some(10_000_000 + nums[0] * 131_072 + nums[1] * 1_024 + nums[2] * 8 + 1)
}

pub fn release_page(version: Option<&str>) -> String {
    version.filter(|v| version_code(v).is_some())
        .map(|v| format!("{RELEASES}/tag/v{v}"))
        .unwrap_or_else(|| RELEASES.into())
}
pub fn asset_url(version: &str, name: &str) -> String {
    format!("{RELEASES}/download/v{version}/{name}")
}
pub fn installer_name(version: &str, target: &str) -> Option<String> {
    Some(match target {
        "windows-x86_64-nsis" => format!("my-ai-assistant_{version}_x64-setup.exe"),
        "windows-x86_64-msi" => format!("my-ai-assistant_{version}_x64_en-US.msi"),
        "darwin-aarch64" => "my-ai-assistant.app.tar.gz".into(),
        "linux-x86_64-appimage" => format!("my-ai-assistant_{version}_amd64.AppImage"),
        "linux-x86_64-deb" => format!("my-ai-assistant_{version}_amd64.deb"),
        "linux-x86_64-rpm" => format!("my-ai-assistant-{version}-1.x86_64.rpm"),
        _ => return None,
    })
}

#[cfg(any(target_os = "linux", test))]
pub fn linux_package_matches(target: &str, bytes: &[u8]) -> bool {
    match target {
        "linux-x86_64-deb" => bytes.starts_with(b"!<arch>\ndebian-binary"),
        "linux-x86_64-rpm" => bytes.starts_with(&[0xed, 0xab, 0xee, 0xdb]),
        "linux-x86_64-appimage" => bytes.starts_with(b"\x7fELF\x02\x01")
            && bytes.get(8..11) == Some(b"AI\x02") && bytes.get(18..20) == Some(&[62, 0]),
        _ => false,
    }
}
pub fn manifest_url(version: &str, platform: &str) -> String {
    asset_url(version, &format!("updater-{platform}.json"))
}
impl Release {
    pub fn validate(&self, platform: &str) -> Result<(), &'static str> {
        if self.project_code != "my-ai-assistant" || self.platform_code != platform {
            return Err("index_identity");
        }
        if version_code(&self.version) != Some(self.version_code) { return Err("index_version"); }
        if let Some(url) = &self.download_url {
            let name = match platform {
                "windows-x64" => format!("my-ai-assistant_{}_x64-setup.exe", self.version),
                "macos-arm64" => format!("my-ai-assistant_{}_aarch64.dmg", self.version),
                "linux-x64" => installer_name(&self.version, "linux-x86_64-appimage").ok_or("unsupported_platform")?,
                _ => return Err("unsupported_platform"),
            };
            if *url != asset_url(&self.version, &name) { return Err("index_url"); }
        }
        if let Some(value) = self.extra.as_ref().and_then(|v| v.get("updater")) {
            if value.get("manifestUrl").and_then(Value::as_str) != Some(manifest_url(&self.version, platform).as_str()) {
                return Err("manifest_url");
            }
        }
        Ok(())
    }
    pub fn has_manifest(&self) -> bool {
        self.extra.as_ref().and_then(|v| v.pointer("/updater/manifestUrl")).and_then(Value::as_str).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_rejects_duplicates_and_sorts_valid_versions_numerically() {
        let entry = |version: &str| HistoryVersion {
            version: version.into(), version_code: version_code(version).unwrap(),
        };
        let versions = validate_history(vec![entry("1.9.0"), entry("1.10.0"), entry("1.3.1")]).unwrap();
        assert_eq!(versions.iter().map(|v| v.version.as_str()).collect::<Vec<_>>(), ["1.10.0", "1.9.0", "1.3.1"]);
        assert!(validate_history(Vec::new()).unwrap().is_empty());
        assert!(validate_history(vec![entry("1.3.1"), entry("1.3.1")]).is_err());
        assert!(validate_history(vec![HistoryVersion { version: "../../latest".into(), version_code: 1 }]).is_err());
        let mut invalid = entry("1.3.1");
        invalid.version_code += 1;
        assert!(validate_history(vec![invalid]).is_err());
    }
    fn fixture() -> Release {
        serde_json::from_value(serde_json::json!({
            "projectCode":"my-ai-assistant", "platformCode":"windows-x64",
            "version":"1.3.0", "versionCode":version_code("1.3.0"),
            "changelog":"更新说明", "downloadUrl":null, "extra":null, "forceUpdate":false
        })).unwrap()
    }
    #[test]
    fn canonical_versions_and_numeric_order() {
        assert_eq!(version_code("1.3.0"), Some(10_134_145));
        for invalid in ["01.3.0", "1.3", "1.3.0-beta", "v1.3.0", "1.3.100", "-1.3.0", "1.3.0 ", "1.3.0/path"] {
            assert!(version_code(invalid).is_none(), "{invalid}");
        }
        assert!(version_code("1.10.0") > version_code("1.9.99"));
        assert_eq!(START_DELAY_SECS, 30);
        assert_eq!(CHECK_INTERVAL_SECS, 86_400);
    }
    #[test]
    fn legacy_index_and_identity_validation() {
        let mut r = fixture();
        assert!(r.validate("windows-x64").is_ok());
        assert!(!r.has_manifest());
        assert!(r.validate("macos-arm64").is_err());
        r.version_code += 1;
        assert_eq!(r.validate("windows-x64"), Err("index_version"));
    }
    #[test]
    fn urls_are_bound_to_project_platform_and_version() {
        let mut r = fixture();
        for url in ["http://github.com/fake", "https://github.com/another/repo/releases/latest", "javascript:alert(1)", "https://github.com/bgluminous/my-ai-assistant/releases/download/v1.2.0/updater-windows-x64.json"] {
            r.extra = Some(serde_json::json!({"updater":{"manifestUrl":url}}));
            assert_eq!(r.validate("windows-x64"), Err("manifest_url"));
        }
        r.extra = Some(serde_json::json!({"updater":{"manifestUrl":manifest_url("1.3.0", "windows-x64")}}));
        assert!(r.validate("windows-x64").is_ok());
        assert_eq!(release_page(Some("oops")), RELEASES);
        assert_eq!(release_page(Some("1.3.0")), format!("{RELEASES}/tag/v1.3.0"));
    }

    #[test]
    fn linux_index_uses_the_appimage_for_manual_download() {
        let mut release = fixture();
        release.platform_code = "linux-x64".into();
        let url = |name| Some(asset_url("1.3.0", name));
        release.download_url = url("my-ai-assistant_1.3.0_amd64.AppImage");
        release.extra = Some(serde_json::json!({"updater":{"manifestUrl":manifest_url("1.3.0","linux-x64")}}));
        assert!(release.validate("linux-x64").is_ok());
        release.download_url = url("my-ai-assistant_1.3.0_amd64.deb");
        assert_eq!(release.validate("linux-x64"), Err("index_url"));
    }

    #[test]
    fn linux_refuses_wrong_packages_even_at_the_expected_download_url() {
        let mut image = [0u8; 20];
        image[..6].copy_from_slice(b"\x7fELF\x02\x01");
        image[8..11].copy_from_slice(b"AI\x02");
        image[18] = 62;
        assert!(linux_package_matches("linux-x86_64-appimage", &image));
        assert!(!linux_package_matches("linux-x86_64-deb", &image));
        image[18] = 183;
        assert!(!linux_package_matches("linux-x86_64-appimage", &image));
        assert!(!linux_package_matches("linux-x86_64-rpm", b"!<arch>\ndebian-binary"));
    }
}
