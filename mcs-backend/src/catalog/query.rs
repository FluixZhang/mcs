//! Strict catalog input and native provider mapping. No raw facet/URL escape hatch.
use super::*;
use serde::{Deserialize, Serialize};

pub const COMMON: &[&str] = &[
    "provider", "q", "game_version", "loader", "category", "game_versions", "loaders",
    "categories", "category_mode", "sort", "offset", "limit",
];
pub const MR: &[&str] = &["environment", "open_source", "license", "author", "disclosures", "groups"];
pub const CF: &[&str] = &["author_id", "primary_author_id", "slug", "game_version_type_id", "sort_order"];
pub const ENVIRONMENTS: &[&str] = &[
    "client_and_server", "client_only", "client_only_server_optional", "singleplayer_only",
    "server_only", "server_only_client_optional", "dedicated_server_only", "client_or_server",
    "client_or_server_prefers_both", "unknown",
];
pub const DISCLOSURES: &[(&str, &str)] = &[
    ("ai_content", "AI 生成内容"), ("ai_content_code", "AI 生成代码"),
    ("ai_content_assets", "AI 生成资源"), ("ai_content_text", "AI 生成文字"),
    ("ai_functionality", "AI 功能"), ("advertisements", "广告"),
    ("epilepsy_triggers", "光敏性癫痫触发因素"), ("system_interactions", "系统交互"),
    ("telemetry", "遥测"), ("telemetry_opt_in", "遥测（选择加入）"),
    ("telemetry_opt_out", "遥测（选择退出）"), ("telemetry_always_active", "遥测（始终启用）"),
    ("derivative_work", "衍生作品"), ("paid_features", "付费功能"), ("archived", "已归档"),
];
pub const LOADERS: &[(&str, u64)] = &[
    ("forge", 1), ("cauldron", 2), ("liteloader", 3), ("fabric", 4), ("quilt", 5), ("neoforge", 6),
];
pub const CF_SORTS: &[(&str, u64, &str)] = &[
    ("featured", 1, "精选"), ("popularity", 2, "热门"), ("updated", 3, "最近更新"),
    ("name", 4, "名称"), ("author", 5, "作者"), ("downloads", 6, "下载最多"),
    ("category", 7, "分类"), ("game_version", 8, "游戏版本"), ("early_access", 9, "抢先体验"),
    ("featured_released", 10, "精选发布时间"), ("released", 11, "最近发布"), ("rating", 12, "平台评分"),
];
pub const MR_SORTS: &[(&str, &str)] = &[
    ("relevance", "相关度"), ("downloads", "下载最多"), ("updated", "最近更新"),
    ("newest", "最新创建"), ("follows", "关注最多"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider { Mr, Cf }

impl Provider {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "modrinth" => Ok(Self::Mr),
            "curseforge" => Ok(Self::Cf),
            _ => Err(Error::bad("invalid_provider")),
        }
    }

    pub fn name(self) -> &'static str {
        match self { Self::Mr => "modrinth", Self::Cf => "curseforge" }
    }

    pub fn origin(self) -> &'static str {
        match self {
            Self::Mr => "https://api.modrinth.com/v2",
            Self::Cf => "https://api.curseforge.com/v1",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Term {
    pub field: String,
    pub value: String,
}

pub fn token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.+".contains(&byte))
}

pub fn id(provider: Provider, value: &str) -> Result<()> {
    let valid = match provider {
        Provider::Cf => !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
            && value.parse::<u64>().is_ok_and(|number| number > 0),
        Provider::Mr => !value.is_empty() && value.len() <= 32
            && value.bytes().all(|byte| byte.is_ascii_alphanumeric()),
    };
    if valid { Ok(()) } else { Err(Error::bad("invalid_stable_id")) }
}

pub fn number(value: &str) -> Result<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::bad("invalid_positive_id"));
    }
    value.parse::<u64>().ok().filter(|number| *number > 0 && *number <= i32::MAX as u64)
        .ok_or_else(|| Error::bad("invalid_positive_id"))
}

pub fn list(params: &BTreeMap<String, String>, single: &str, multi: &str, maximum: usize) -> Result<Vec<String>> {
    if params.contains_key(single) && params.contains_key(multi) {
        return Err(Error::bad("single_multi_conflict"));
    }
    let values = if let Some(raw) = params.get(multi) {
        serde_json::from_str::<Vec<String>>(raw).map_err(|_| Error::bad("expected_json_string_array"))?
    } else {
        params.get(single).cloned().into_iter().collect()
    };
    let unique = values.iter().collect::<std::collections::HashSet<_>>().len();
    if values.len() > maximum || (params.contains_key(multi) && values.is_empty())
        || values.iter().any(|value| !token(value)) || unique != values.len()
    {
        return Err(Error::bad("invalid_multiselect"));
    }
    Ok(values)
}

pub fn page(params: &BTreeMap<String, String>, provider: Provider) -> Result<(usize, usize)> {
    let parse = |key: &str, default: usize| params.get(key)
        .map(|value| value.parse::<usize>().map_err(|_| Error::bad("invalid_pagination")))
        .unwrap_or(Ok(default));
    let offset = parse("offset", 0)?;
    let limit = parse("limit", 16)?;
    if limit == 0 || limit > 50 || offset > 1_000_000
        || (provider == Provider::Cf && offset.saturating_add(limit) > 10000)
    {
        return Err(Error::bad("pagination_out_of_range"));
    }
    Ok((offset, limit))
}

pub fn keys(params: &BTreeMap<String, String>, allowed: &[&str]) -> Result<()> {
    if params.len() > 32 || params.iter().any(|(key, value)| !allowed.contains(&key.as_str()) || value.len() > 8192) {
        Err(Error::bad("unsupported_filter"))
    } else {
        Ok(())
    }
}

fn facet(field: &str, value: &str) -> Result<String> {
    let upstream = match field {
        "category" | "loader" => "categories",
        "game_version" => "versions",
        "environment" => "environment",
        "open_source" => "open_source",
        "license" => "license",
        "author" => "author",
        "disclosure" => "disclosure_types",
        "project_id" => "project_id",
        _ => return Err(Error::bad("unsupported_typed_field")),
    };
    if !token(value) { return Err(Error::bad("invalid_facet_value")); }
    if field == "disclosure" && !DISCLOSURES.iter().any(|(id, _)| *id == value) {
        return Err(Error::bad("invalid_disclosure"));
    }
    if field == "project_id" { id(Provider::Mr, value)?; }
    if field == "environment" && !ENVIRONMENTS.contains(&value) {
        return Err(Error::bad("invalid_environment"));
    }
    if field == "open_source" && !matches!(value, "true" | "false") {
        return Err(Error::bad("invalid_boolean"));
    }
    if field == "loader" && (!LOADERS.iter().any(|(loader, _)| *loader == value) || value == "cauldron") {
        return Err(Error::bad("unsupported_loader"));
    }
    Ok(format!("{upstream}:{value}"))
}

#[derive(Debug)]
pub struct Search {
    pub provider: Provider,
    pub offset: usize,
    pub limit: usize,
    pub upstream: Vec<(String, String)>,
    pub categories: Vec<String>,
    pub groups: Vec<Vec<Term>>,
}

impl Search {
    pub fn parse(params: &BTreeMap<String, String>) -> Result<Self> {
        let provider = Provider::parse(params.get("provider").map(String::as_str).unwrap_or(""))?;
        let allowed: Vec<_> = COMMON.iter().chain(if provider == Provider::Mr { MR } else { CF }).copied().collect();
        keys(params, &allowed)?;
        let (offset, limit) = page(params, provider)?;
        let category_mode = params.get("category_mode").map(String::as_str)
            .unwrap_or(if provider == Provider::Cf { "all" } else { "any" });
        if !matches!(category_mode, "all" | "any") || (provider == Provider::Cf && category_mode != "all") {
            return Err(Error::bad("unsupported_category_mode"));
        }
        let categories = list(params, "category", "categories", 10)?;
        let games = list(params, "game_version", "game_versions", if provider == Provider::Cf { 4 } else { 16 })?;
        let loaders = list(params, "loader", "loaders", 5)?;
        if loaders.iter().any(|loader| !LOADERS.iter().any(|(id, _)| id == loader)
            || (provider == Provider::Mr && loader == "cauldron"))
        {
            return Err(Error::bad("unsupported_loader"));
        }
        let keyword = params.get("q").cloned().unwrap_or_default();
        if keyword.len() > 256 || keyword.chars().any(char::is_control) {
            return Err(Error::bad("invalid_keyword"));
        }
        let sort = params.get("sort").map(String::as_str).unwrap_or("default");
        let mut result = Self { provider, offset, limit, upstream: vec![], categories, groups: vec![] };
        if provider == Provider::Mr {
            result.modrinth(params, &games, &loaders, keyword, sort, category_mode)?;
        } else {
            result.curseforge(params, &games, &loaders, keyword, sort)?;
        }
        Ok(result)
    }

    fn modrinth(
        &mut self, params: &BTreeMap<String, String>, games: &[String], loaders: &[String],
        keyword: String, sort: &str, category_mode: &str,
    ) -> Result<()> {
        let mut facets = vec![vec!["project_type:mod".to_string()]];
        for (field, values) in [("category", self.categories.as_slice()), ("game_version", games), ("loader", loaders)] {
            if values.is_empty() { continue; }
            if field == "category" && category_mode == "all" {
                for value in values { facets.push(vec![facet(field, value)?]); }
            } else {
                facets.push(values.iter().map(|value| facet(field, value)).collect::<Result<_>>()?);
            }
        }
        for field in ["environment", "open_source", "license", "author"] {
            if let Some(value) = params.get(field) { facets.push(vec![facet(field, value)?]); }
        }
        if let Some(raw) = params.get("disclosures") {
            let disclosures: Vec<String> = serde_json::from_str(raw).map_err(|_| Error::bad("invalid_disclosures"))?;
            if disclosures.is_empty() || disclosures.len() > 16 { return Err(Error::bad("invalid_disclosures")); }
            facets.push(disclosures.iter().map(|value| facet("disclosure", value)).collect::<Result<_>>()?);
        }
        if let Some(raw) = params.get("groups") {
            self.groups = serde_json::from_str(raw).map_err(|_| Error::bad("invalid_groups"))?;
            if self.groups.is_empty() || self.groups.len() > 8 { return Err(Error::bad("invalid_groups")); }
            for group in &self.groups {
                if group.is_empty() || group.len() > 8 { return Err(Error::bad("invalid_groups")); }
                // Keep functional categories separate from loader compatibility.
                if group.iter().any(|term| term.field == "loader") && group.iter().any(|term| term.field == "category") {
                    return Err(Error::bad("loader_category_or_not_allowed"));
                }
                facets.push(group.iter().map(|term| facet(&term.field, &term.value)).collect::<Result<_>>()?);
            }
        }
        let index = if sort == "default" { "relevance" } else { sort };
        if !MR_SORTS.iter().any(|(id, _)| *id == index) { return Err(Error::bad("unsupported_sort")); }
        self.upstream.extend([
            ("query".into(), keyword), ("facets".into(), json!(facets).to_string()),
            ("index".into(), index.into()), ("offset".into(), self.offset.to_string()),
            ("limit".into(), self.limit.to_string()),
        ]);
        Ok(())
    }

    fn curseforge(
        &mut self, params: &BTreeMap<String, String>, games: &[String], loaders: &[String],
        keyword: String, sort: &str,
    ) -> Result<()> {
        if !loaders.is_empty() && games.is_empty() { return Err(Error::bad("loader_requires_game_version")); }
        self.upstream.extend([
            ("gameId".into(), "432".into()), ("classId".into(), "6".into()),
            ("searchFilter".into(), keyword), ("index".into(), self.offset.to_string()),
            ("pageSize".into(), self.limit.to_string()),
        ]);
        if sort != "default" {
            let field = CF_SORTS.iter().find(|(id, _, _)| *id == sort)
                .ok_or_else(|| Error::bad("unsupported_sort"))?.1;
            self.upstream.push(("sortField".into(), field.to_string()));
        }
        if let Some(order) = params.get("sort_order") {
            if !matches!(order.as_str(), "asc" | "desc") || sort == "default" {
                return Err(Error::bad("invalid_sort_order"));
            }
            self.upstream.push(("sortOrder".into(), order.clone()));
        } else if sort != "default" {
            self.upstream.push(("sortOrder".into(), if sort == "name" { "asc" } else { "desc" }.into()));
        }
        for (single, multi, values, wire_one, wire_many) in [
            ("category", "categories", self.categories.as_slice(), "categoryId", "categoryIds"),
            ("game_version", "game_versions", games, "gameVersion", "gameVersions"),
            ("loader", "loaders", loaders, "modLoaderType", "modLoaderTypes"),
        ] {
            if values.is_empty() { continue; }
            let mapped: Vec<Value> = values.iter().map(|value| match single {
                "category" => number(value).map(|number| json!(number)),
                "loader" => Ok(json!(LOADERS.iter().find(|(id, _)| *id == value).unwrap().1)),
                _ => Ok(json!(value)),
            }).collect::<Result<_>>()?;
            if params.contains_key(multi) {
                self.upstream.push((wire_many.into(), json!(mapped).to_string()));
            } else {
                let value = mapped[0].as_str().map(str::to_owned).unwrap_or_else(|| mapped[0].to_string());
                self.upstream.push((wire_one.into(), value));
            }
        }
        for (field, wire) in [
            ("author_id", "authorId"), ("primary_author_id", "primaryAuthorId"),
            ("game_version_type_id", "gameVersionTypeId"),
        ] {
            if let Some(value) = params.get(field) { self.upstream.push((wire.into(), number(value)?.to_string())); }
        }
        if let Some(slug) = params.get("slug") {
            if !token(slug) { return Err(Error::bad("invalid_slug")); }
            self.upstream.push(("slug".into(), slug.clone()));
        }
        Ok(())
    }
}
