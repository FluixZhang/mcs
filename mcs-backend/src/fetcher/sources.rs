//! Operator-selected services. These bases are not download/redirect allowlists.
use super::defaults;
use crate::config::{ConfigFieldDef, ConfigFieldType, ConfigStore, ConfigValue};

#[derive(Clone, Copy)]
pub(crate) struct Source(pub &'static str, pub &'static str);

pub(crate) const MOJANG: Source = Source("mojang_manifest_url", defaults::MOJANG_MANIFEST_URL);
pub(crate) const MR: Source = Source("modrinth_base_url", defaults::MODRINTH_BASE_URL);
pub(crate) const CF: Source = Source("curseforge_base_url", defaults::CURSEFORGE_BASE_URL);
pub(crate) const FABRIC: Source = Source("fabric_meta_base_url", "https://meta.fabricmc.net/v2");
pub(crate) const FORGE: Source = Source("forge_maven_base_url", "https://maven.minecraftforge.net");
pub(crate) const NEO: Source = Source(
    "neoforge_maven_base_url",
    "https://maven.neoforged.net/releases",
);
pub(crate) const ADOPTIUM: Source = Source("adoptium_base_url", "https://api.adoptium.net/v3");
pub(crate) const FABRIC_MAVEN: Source = Source("fabric_maven_base_url", "https://maven.fabricmc.net");
pub(crate) const FABRIC_INSTALLER: Source = Source("fabric_installer_version", "auto");
pub(crate) const UA: Source = Source("user_agent", defaults::USER_AGENT);

impl Source {
    pub async fn read(self, store: Option<&dyn ConfigStore>) -> String {
        if let Some(store) = store {
            if let Ok(ConfigValue::String(value)) = store.get("fetcher", self.0).await {
                if crate::config::validator::service_setting_valid(self.0, &value) {
                    return value;
                }
            }
        }
        self.1.to_owned()
    }

    pub async fn base(self, store: Option<&dyn ConfigStore>) -> String {
        self.read(store).await.trim_end_matches('/').to_owned()
    }
}

/// A metadata mirror is not authority to disclose a deployment credential.
/// A private reverse proxy must supply its own CurseForge authentication.
pub(crate) fn official_cf(base: &str) -> bool {
    crate::config::validator::service_setting_valid(CF.0, base)
        && reqwest::Url::parse(base).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("api.curseforge.com")
                && url.port_or_known_default() == Some(443)
        })
}

fn safe_metadata_hop(first: &reqwest::Url, next: &reqwest::Url) -> bool {
    if first.scheme() == "https"
        && first.host_str() == Some("api.curseforge.com")
        && first.port_or_known_default() == Some(443)
    {
        // reqwest does not strip arbitrary headers (x-api-key) on cross-origin redirects.
        return first.origin() == next.origin()
            && next.username().is_empty()
            && next.password().is_none();
    }
    for provider in [crate::catalog::Provider::Cf, crate::catalog::Provider::Mr] {
        let trusted = crate::api_mods::additions::resolver::is_trusted_cdn_url;
        if trusted(provider, first.as_str()) {
            return trusted(provider, next.as_str());
        }
    }
    true // no credentials and not a protected archive; retain normal redirect behavior
}

pub(crate) fn metadata_redirects() -> reqwest::redirect::Policy {
    let standard = reqwest::redirect::Policy::default();
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt
            .previous()
            .first()
            .is_some_and(|first| !safe_metadata_hop(first, attempt.url()))
        {
            return attempt.stop();
        }
        standard.redirect(attempt)
    })
}

pub(crate) async fn api_timeout(store: Option<&dyn ConfigStore>) -> std::time::Duration {
    let configured = if let Some(store) = store {
        store
            .get("fetcher", "request_timeout_secs")
            .await
            .ok()
            .and_then(|v| v.as_u64())
    } else {
        None
    };
    std::time::Duration::from_secs(
        configured
            .filter(|s| (3..=300).contains(s))
            .unwrap_or(defaults::REQUEST_TIMEOUT_SECS as u64),
    )
}

pub(super) fn schema() -> Vec<ConfigFieldDef> {
    [
        (FABRIC, "Fabric Meta API 基础地址"),
        (FABRIC_MAVEN, "Fabric Maven 基础地址"),
        (FORGE, "Forge Maven 基础地址"),
        (NEO, "NeoForge Maven 基础地址"),
        (ADOPTIUM, "Adoptium API 基础地址"),
        (FABRIC_INSTALLER, "Fabric 服务端安装器版本（auto 为自动选择最新稳定版）"),
    ]
    .into_iter()
    .map(|(source, label)| ConfigFieldDef {
        key: source.0.into(),
        label: label.into(),
        description: label.into(),
        field_type: ConfigFieldType::String {
            min_len: Some(1),
            max_len: Some(255),
        },
        default_value: ConfigValue::String(source.1.into()),
        requires_restart: false,
        group: "官方数据源".into(),
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_keep_credentials_and_cdn_trust_boundaries() {
        let hop = |from, to| {
            safe_metadata_hop(
                &reqwest::Url::parse(from).unwrap(),
                &reqwest::Url::parse(to).unwrap(),
            )
        };
        assert!(hop(
            "https://api.curseforge.com/v1/search?q=test",
            "https://api.curseforge.com/v1/mods"
        ));
        assert!(!hop(
            "https://api.curseforge.com/v1/search?q=test",
            "https://edge.forgecdn.net/files/x"
        ));
        assert!(hop(
            "https://edge.forgecdn.net/files/x",
            "https://mediafilez.forgecdn.net/files/x"
        ));
        assert!(!hop(
            "https://edge.forgecdn.net/files/x",
            "https://mirror.test/files/x"
        ));
        assert!(hop(
            "https://mirror.test/v2",
            "https://upstream.test/versions"
        ));
    }

    #[test]
    fn credentials_belong_to_one_official_https_origin() {
        assert!(official_cf(CF.1));
        assert!(official_cf("https://api.curseforge.com:443/v1"));
        for other in [
            "http://api.curseforge.com/v1",
            "https://api.curseforge.com.evil.test/v1",
            "https://api.curseforge.com@evil.test/v1",
            "https://api.curseforge.com:444/v1",
            "https://mirror.test/v1",
        ] {
            assert!(!official_cf(other));
        }
    }
}
