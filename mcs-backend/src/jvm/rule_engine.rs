use crate::jvm::traits::JvmRuleEngine;
use crate::jvm::types::*;
use crate::modpack::ModLoaderType;

/// 默认全局 JVM 版本推断规则引擎
#[derive(Debug, Default, Clone)]
pub struct DefaultJvmRuleEngine;

impl DefaultJvmRuleEngine {
    pub fn new() -> Self {
        Self
    }

    /// 解析语义化小版本元组 (major, minor, patch)
    fn parse_mc_version(version: &str) -> Option<(u32, u32, u32)> {
        let clean = version.trim();
        let parts: Vec<&str> = clean.split('.').collect();
        if parts.is_empty() {
            return None;
        }

        let major: u32 = parts[0].parse().ok()?;
        let minor: u32 = if parts.len() > 1 {
            parts[1].parse().ok()?
        } else {
            0
        };
        let patch: u32 = if parts.len() > 2 {
            // 处理形如 "4-rc1" 的后缀
            let patch_str = parts[2].split('-').next().unwrap_or("0");
            patch_str.parse().ok().unwrap_or(0)
        } else {
            0
        };

        Some((major, minor, patch))
    }
}

impl JvmRuleEngine for DefaultJvmRuleEngine {
    fn resolve_requirement(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<JvmRequirement, JvmError> {
        let (major, minor, patch) = Self::parse_mc_version(mc_version).ok_or_else(|| {
            JvmError::UnrecognizedVersionString(format!(
                "Invalid Minecraft version format: '{}'",
                mc_version
            ))
        })?;

        if major == 26 {
            return Ok(JvmRequirement {
                recommended_major: 25,
                min_major: 25,
                max_major: None,
                allow_higher_compatible: true,
                blacklisted_versions: vec![],
                explanation: "Minecraft 26.x requires Java 25 or newer.".into(),
            });
        }
        if major != 1 {
            return Ok(JvmRequirement {
                recommended_major: 21,
                min_major: 21,
                max_major: None,
                allow_higher_compatible: true,
                blacklisted_versions: vec![],
                explanation: format!("Future MC version {}.x defaults to Java 21+", major),
            });
        }

        // 1. 旧时代: < 1.17 (例如 1.7.10, 1.12.2, 1.16.5)
        if minor < 17 {
            let is_forge = matches!(loader, Some(ModLoaderType::Forge));
            return Ok(JvmRequirement {
                recommended_major: 8,
                min_major: 8,
                max_major: if is_forge { Some(8) } else { Some(11) },
                allow_higher_compatible: !is_forge,
                blacklisted_versions: vec![],
                explanation: if is_forge {
                    format!("Minecraft 1.{}.{} (Forge) requires Java 8 strictly due to coremod and reflection constraints.", minor, patch)
                } else {
                    format!("Minecraft 1.{}.{} requires Java 8 (Java 11 allowed for modern vanilla/paper).", minor, patch)
                },
            });
        }

        // 2. 过渡版: 1.17 / 1.17.1 (Java 16)
        if minor == 17 {
            return Ok(JvmRequirement {
                recommended_major: 16,
                min_major: 16,
                max_major: None,
                allow_higher_compatible: true,
                blacklisted_versions: vec![],
                explanation: "Minecraft 1.17 introduces Java 16 requirement. Java 17+ is compatible.".to_string(),
            });
        }

        // 3. 经典现代版: 1.18 ~ 1.20.4 (Java 17)
        if (18..=19).contains(&minor) || (minor == 20 && patch <= 4) {
            return Ok(JvmRequirement {
                recommended_major: 17,
                min_major: 17,
                max_major: None,
                allow_higher_compatible: true,
                blacklisted_versions: vec![],
                explanation: format!(
                    "Minecraft 1.{}.{} targets Java 17 LTS. Java 21 is compatible in most environments.",
                    minor, patch
                ),
            });
        }

        // 4. 最新演进版: >= 1.20.5 (含 1.20.6, 1.21, 1.21.1+) (Java 21)
        Ok(JvmRequirement {
            recommended_major: 21,
            min_major: 21,
            max_major: None,
            allow_higher_compatible: true,
            blacklisted_versions: vec![],
            explanation: format!(
                "Minecraft 1.{}.{} strictly requires Java 21 LTS or newer.",
                minor, patch
            ),
        })
    }
}
